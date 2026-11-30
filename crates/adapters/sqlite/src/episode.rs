//! 负责 Episode 聚合及其成交、资金费、结算、分页投影和 Hedging 计数的持久化；输入是 Episode 端口命令，输出是聚合与事件页面；不负责交易执行、策略计算或账本事实。

use super::{
    Episode, EpisodeEventQuery, EpisodeFill, EpisodeFillPage, EpisodeFunding, EpisodeFundingPage,
    EpisodePage, EpisodeQuery, EpisodeStateError, EpisodeStatePort, EpisodeStatus,
    SqlitePersistenceAdapter, deserialize_episode, episode_constraint_or_storage,
    episode_event_exists, episode_storage_error, fill_matches_episode, insert_episode,
    list_episode_events, load_episode, load_episode_query, load_open_episode,
    query_episode_event_page, query_episode_page, query_hedging_event_page, serialize_episode,
    update_episode, validate_episode_identity, validate_episode_seed_and_fill,
};
use async_trait::async_trait;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;

#[async_trait]
impl EpisodeStatePort for SqlitePersistenceAdapter {
    async fn record_episode_fill(
        &self,
        seed: Episode,
        mut fill: EpisodeFill,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        validate_episode_seed_and_fill(&seed, &fill)?;
        self.with_episode_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(episode_storage_error)?;
            if episode_event_exists(&transaction, "episode_fills", &fill.event_id)? {
                return Ok(None);
            }
            let latest_close = transaction
                .query_row(
                    "SELECT MAX(close_time_ns) FROM episodes WHERE hedging = ?1",
                    params![seed.hedging],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(episode_storage_error)?;
            if latest_close.is_some_and(|watermark| fill.fill.timestamp_ns <= watermark) {
                return Ok(None);
            }
            let mut episode = load_open_episode(&transaction, &seed.hedging)?;
            if episode.is_none() {
                insert_episode(&transaction, &seed)?;
                episode = Some(seed);
            }
            let mut episode = episode.expect("episode inserted or loaded");
            fill.episode.clone_from(&episode.id);
            if !fill_matches_episode(&fill, &episode) {
                return Err(EpisodeStateError::Conflict(
                    "fill does not match the open episode leg".into(),
                ));
            }
            episode.apply_fill(&fill);
            transaction
                .execute(
                    "INSERT INTO episode_fills (event_id, episode_id, timestamp_ns, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![
                        fill.event_id,
                        episode.id,
                        fill.fill.timestamp_ns,
                        serialize_episode(&fill)?
                    ],
                )
                .map_err(episode_constraint_or_storage("episode fill already exists"))?;
            update_episode(&transaction, &episode)?;
            transaction.commit().map_err(episode_storage_error)?;
            Ok(Some(episode))
        })
        .await
    }

    async fn record_episode_funding(
        &self,
        funding: EpisodeFunding,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        if funding.event_id.trim().is_empty()
            || funding.episode.trim().is_empty()
            || funding.payment_id.trim().is_empty()
            || funding.timestamp_ns < 0
        {
            return Err(EpisodeStateError::InvalidRequest(
                "episode funding identity or timestamp is invalid".into(),
            ));
        }
        self.with_episode_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(episode_storage_error)?;
            let Some(mut episode) = load_episode(&transaction, &funding.episode)? else {
                return Ok(None);
            };
            if funding.timestamp_ns < episode.open_time_ns
                || episode
                    .close_time_ns
                    .is_some_and(|close| funding.timestamp_ns >= close)
            {
                return Ok(None);
            }
            if !upsert_funding(&transaction, &funding)? {
                return Ok(None);
            }
            rebuild_funding_totals(&transaction, &mut episode)?;
            update_episode(&transaction, &episode)?;
            transaction.commit().map_err(episode_storage_error)?;
            Ok(Some(episode))
        })
        .await
    }

    async fn begin_episode_settling(
        &self,
        id: &str,
        close_time_ns: i64,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        validate_episode_identity(id)?;
        if close_time_ns < 0 {
            return Err(EpisodeStateError::InvalidRequest(
                "episode close timestamp must not be negative".into(),
            ));
        }
        let id = id.to_owned();
        self.with_episode_connection(move |connection| {
            let Some(mut episode) = load_episode(connection, &id)? else {
                return Ok(None);
            };
            if episode.status != EpisodeStatus::Open {
                return Ok(None);
            }
            episode.begin_settling(close_time_ns);
            update_episode(connection, &episode)?;
            Ok(Some(episode))
        })
        .await
    }

    async fn append_settling_history(
        &self,
        episode: &str,
        fills: Vec<EpisodeFill>,
        fundings: Vec<EpisodeFunding>,
    ) -> Result<(), EpisodeStateError> {
        validate_episode_identity(episode)?;
        let episode_id = episode.to_owned();
        self.with_episode_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(episode_storage_error)?;
            let Some(current) = load_episode(&transaction, &episode_id)? else {
                return Err(EpisodeStateError::InvalidRequest(
                    "settling history references a missing episode".into(),
                ));
            };
            if current.status != EpisodeStatus::Settling {
                return Err(EpisodeStateError::Conflict(
                    "episode is not settling".into(),
                ));
            }
            let close_time_ns = current.close_time_ns.ok_or_else(|| {
                EpisodeStateError::CorruptData("settling episode has no close time".into())
            })?;
            for fill in &fills {
                if fill.episode != current.id
                    || fill.event_id.trim().is_empty()
                    || fill.fill.fill_id.trim().is_empty()
                    || fill.fill.timestamp_ns < current.open_time_ns
                    || fill.fill.timestamp_ns > close_time_ns
                    || fill.fill.price <= rust_decimal::Decimal::ZERO
                    || fill.fill.signed_quantity.is_zero()
                    || !fill_matches_episode(fill, &current)
                {
                    return Err(EpisodeStateError::InvalidRequest(
                        "settling history fill does not match the episode window".into(),
                    ));
                }
                if !episode_event_exists(&transaction, "episode_fills", &fill.event_id)? {
                    transaction
                        .execute(
                            "INSERT INTO episode_fills
                             (event_id, episode_id, timestamp_ns, payload_json)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![
                                fill.event_id,
                                fill.episode,
                                fill.fill.timestamp_ns,
                                serialize_episode(fill)?
                            ],
                        )
                        .map_err(episode_constraint_or_storage(
                            "settling history fill already exists",
                        ))?;
                }
            }
            for funding in &fundings {
                if funding.episode != current.id
                    || funding.event_id.trim().is_empty()
                    || funding.payment_id.trim().is_empty()
                    || funding.timestamp_ns < current.open_time_ns
                    || funding.timestamp_ns > close_time_ns
                {
                    return Err(EpisodeStateError::InvalidRequest(
                        "settling history funding does not match the episode window".into(),
                    ));
                }
                upsert_funding(&transaction, funding)?;
            }
            transaction.commit().map_err(episode_storage_error)
        })
        .await
    }

    async fn close_episode(
        &self,
        id: &str,
        long_last_price: rust_decimal::Decimal,
        short_last_price: rust_decimal::Decimal,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        validate_episode_identity(id)?;
        if long_last_price <= rust_decimal::Decimal::ZERO
            || short_last_price <= rust_decimal::Decimal::ZERO
        {
            return Err(EpisodeStateError::InvalidRequest(
                "episode close prices must be positive".into(),
            ));
        }
        let id = id.to_owned();
        self.with_episode_connection(move |connection| {
            let Some(mut episode) = load_episode(connection, &id)? else {
                return Ok(None);
            };
            if episode.status != EpisodeStatus::Settling {
                return Ok(None);
            }
            episode.close(long_last_price, short_last_price);
            update_episode(connection, &episode)?;
            Ok(Some(episode))
        })
        .await
    }

    #[allow(clippy::too_many_lines)] // Keep revision validation and complete history replacement in one transaction.
    async fn finalize_episode(
        &self,
        episode: Episode,
        fills: Vec<EpisodeFill>,
        fundings: Vec<EpisodeFunding>,
    ) -> Result<Option<Episode>, EpisodeStateError> {
        if episode.status != EpisodeStatus::Closed || !episode.is_valid() {
            return Err(EpisodeStateError::InvalidRequest(
                "episode finalization requires a valid Closed aggregate".into(),
            ));
        }
        for fill in &fills {
            if fill.episode != episode.id || !fill_matches_episode(fill, &episode) {
                return Err(EpisodeStateError::InvalidRequest(
                    "episode finalization fill does not match the target episode".into(),
                ));
            }
        }
        for funding in &fundings {
            if funding.episode != episode.id
                || funding.event_id.trim().is_empty()
                || funding.payment_id.trim().is_empty()
                || funding.timestamp_ns < episode.open_time_ns
                || episode
                    .close_time_ns
                    .is_some_and(|close| funding.timestamp_ns > close)
            {
                return Err(EpisodeStateError::InvalidRequest(
                    "episode finalization funding does not match the target episode".into(),
                ));
            }
        }
        self.with_episode_connection(move |connection| {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(episode_storage_error)?;
            let Some(current) = load_episode(&transaction, &episode.id)? else {
                return Ok(None);
            };
            if current.status != EpisodeStatus::Settling {
                return Ok(None);
            }
            if current.hedging != episode.hedging
                || current.long != episode.long
                || current.short != episode.short
                || current.open_time_ns != episode.open_time_ns
                || current.close_time_ns != episode.close_time_ns
            {
                return Err(EpisodeStateError::Conflict(
                    "episode immutable identity changed during finalization".into(),
                ));
            }
            for stored in load_fundings(&transaction, &episode.id)? {
                if stored.revision > 0
                    && !fundings.iter().any(|incoming| {
                        incoming.event_id == stored.event_id && incoming.revision >= stored.revision
                    })
                {
                    return Ok(None);
                }
            }
            transaction
                .execute(
                    "DELETE FROM episode_fills WHERE episode_id = ?1",
                    params![episode.id],
                )
                .map_err(episode_storage_error)?;
            transaction
                .execute(
                    "DELETE FROM episode_fundings WHERE episode_id = ?1",
                    params![episode.id],
                )
                .map_err(episode_storage_error)?;
            for fill in &fills {
                transaction
                    .execute(
                        "INSERT INTO episode_fills
                         (event_id, episode_id, timestamp_ns, payload_json)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            fill.event_id,
                            fill.episode,
                            fill.fill.timestamp_ns,
                            serialize_episode(fill)?
                        ],
                    )
                    .map_err(episode_constraint_or_storage(
                        "episode finalization contains duplicate fills",
                    ))?;
            }
            for funding in &fundings {
                transaction
                    .execute(
                        "INSERT INTO episode_fundings
                         (event_id, episode_id, timestamp_ns, payload_json)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            funding.event_id,
                            funding.episode,
                            funding.timestamp_ns,
                            serialize_episode(funding)?
                        ],
                    )
                    .map_err(episode_constraint_or_storage(
                        "episode finalization contains duplicate fundings",
                    ))?;
            }
            update_episode(&transaction, &episode)?;
            transaction.commit().map_err(episode_storage_error)?;
            Ok(Some(episode))
        })
        .await
    }

    async fn delete_empty_episode(&self, id: &str) -> Result<bool, EpisodeStateError> {
        validate_episode_identity(id)?;
        let id = id.to_owned();
        self.with_episode_connection(move |connection| {
            let changed = connection
                .execute(
                    "DELETE FROM episodes
                     WHERE id = ?1 AND status = 'open'
                       AND NOT EXISTS (SELECT 1 FROM episode_fills WHERE episode_id = ?1)
                       AND NOT EXISTS (SELECT 1 FROM episode_fundings WHERE episode_id = ?1)",
                    params![id],
                )
                .map_err(episode_storage_error)?;
            Ok(changed > 0)
        })
        .await
    }

    async fn get_episode(&self, id: &str) -> Result<Option<Episode>, EpisodeStateError> {
        validate_episode_identity(id)?;
        let id = id.to_owned();
        self.with_episode_connection(move |connection| load_episode(connection, &id))
            .await
    }

    async fn latest_episode(&self, hedging: &str) -> Result<Option<Episode>, EpisodeStateError> {
        validate_episode_identity(hedging)?;
        let hedging = hedging.to_owned();
        self.with_episode_connection(move |connection| {
            load_episode_query(
                connection,
                "SELECT payload_json FROM episodes WHERE hedging = ?1
                 ORDER BY open_time_ns DESC, id ASC LIMIT 1",
                &hedging,
            )
        })
        .await
    }

    async fn count_episodes(&self, hedging: &str) -> Result<u64, EpisodeStateError> {
        validate_episode_identity(hedging)?;
        let hedging = hedging.to_owned();
        self.with_episode_connection(move |connection| {
            let count = connection
                .query_row(
                    "SELECT COUNT(*) FROM episodes WHERE hedging = ?1",
                    params![hedging],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(episode_storage_error)?;
            u64::try_from(count).map_err(episode_storage_error)
        })
        .await
    }

    async fn list_episodes(
        &self,
        hedging: Option<&str>,
        statuses: &[EpisodeStatus],
        limit: u32,
    ) -> Result<Vec<Episode>, EpisodeStateError> {
        if !(1..=1_000).contains(&limit) {
            return Err(EpisodeStateError::InvalidRequest(
                "episode list limit must be between 1 and 1000".into(),
            ));
        }
        if let Some(hedging) = hedging {
            validate_episode_identity(hedging)?;
        }
        let hedging = hedging.map(str::to_owned);
        let statuses = statuses.to_vec();
        self.with_episode_connection(move |connection| {
            let (sql, value) = if let Some(hedging) = hedging {
                (
                    "SELECT payload_json FROM episodes WHERE hedging = ?1
                     ORDER BY open_time_ns DESC, id DESC",
                    Some(hedging),
                )
            } else {
                (
                    "SELECT payload_json FROM episodes ORDER BY open_time_ns DESC, id DESC",
                    None,
                )
            };
            let mut statement = connection.prepare(sql).map_err(episode_storage_error)?;
            let rows = if let Some(value) = value {
                statement
                    .query_map(params![value], |row| row.get::<_, String>(0))
                    .map_err(episode_storage_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(episode_storage_error)?
            } else {
                statement
                    .query_map([], |row| row.get::<_, String>(0))
                    .map_err(episode_storage_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(episode_storage_error)?
            };
            rows.into_iter()
                .map(|payload| deserialize_episode::<Episode>(&payload, "episode"))
                .filter(|result| match result {
                    Ok(episode) => statuses.is_empty() || statuses.contains(&episode.status),
                    Err(_) => true,
                })
                .take(limit as usize)
                .collect()
        })
        .await
    }

    async fn list_episode_fills(
        &self,
        episode: &str,
        limit: u32,
    ) -> Result<Vec<EpisodeFill>, EpisodeStateError> {
        list_episode_events(self, "episode_fills", episode, limit, "episode fill").await
    }

    async fn list_episode_fundings(
        &self,
        episode: &str,
        limit: u32,
    ) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
        list_episode_events(self, "episode_fundings", episode, limit, "episode funding").await
    }

    async fn query_episodes(&self, query: EpisodeQuery) -> Result<EpisodePage, EpisodeStateError> {
        if !query.is_valid() {
            return Err(EpisodeStateError::InvalidRequest(
                "episode query is invalid".into(),
            ));
        }
        self.with_episode_connection(move |connection| query_episode_page(connection, &query))
            .await
    }

    async fn query_episode_fills(
        &self,
        episode: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        let page = query_episode_event_page::<EpisodeFill>(
            self,
            "episode_fills",
            episode,
            query,
            "episode fill",
        )
        .await?;
        Ok(EpisodeFillPage {
            items: page.items,
            cursor: page.cursor,
        })
    }

    async fn query_episode_fundings(
        &self,
        episode: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        let page = query_episode_event_page::<EpisodeFunding>(
            self,
            "episode_fundings",
            episode,
            query,
            "episode funding",
        )
        .await?;
        Ok(EpisodeFundingPage {
            items: page.items,
            cursor: page.cursor,
        })
    }

    async fn query_hedging_fills(
        &self,
        hedging: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFillPage, EpisodeStateError> {
        let page = query_hedging_event_page::<EpisodeFill>(
            self,
            "episode_fills",
            hedging,
            query,
            "episode fill",
        )
        .await?;
        Ok(EpisodeFillPage {
            items: page.items,
            cursor: page.cursor,
        })
    }

    async fn query_hedging_fundings(
        &self,
        hedging: &str,
        query: EpisodeEventQuery,
    ) -> Result<EpisodeFundingPage, EpisodeStateError> {
        let page = query_hedging_event_page::<EpisodeFunding>(
            self,
            "episode_fundings",
            hedging,
            query,
            "episode funding",
        )
        .await?;
        Ok(EpisodeFundingPage {
            items: page.items,
            cursor: page.cursor,
        })
    }
}

/// A projection may be replaced; its immutable allocation revisions remain in the ledger.
fn upsert_funding(
    connection: &Connection,
    funding: &EpisodeFunding,
) -> Result<bool, EpisodeStateError> {
    let existing = connection
        .query_row(
            "SELECT payload_json FROM episode_fundings WHERE event_id = ?1",
            params![funding.event_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(episode_storage_error)?
        .map(|payload| deserialize_episode::<EpisodeFunding>(&payload, "episode funding"))
        .transpose()?;
    if let Some(existing) = existing {
        if existing.episode != funding.episode
            || existing.leg != funding.leg
            || existing.payment_id != funding.payment_id
            || existing.asset != funding.asset
            || existing.timestamp_ns != funding.timestamp_ns
        {
            return Err(EpisodeStateError::Conflict(
                "funding revision changed payment identity".into(),
            ));
        }
        if funding.revision < existing.revision {
            return Ok(false);
        }
        if funding.revision == existing.revision {
            if funding.amount != existing.amount {
                return Err(EpisodeStateError::Conflict(
                    "funding amount changed without a new allocation revision".into(),
                ));
            }
            if existing.amount_quote.is_some() || funding.amount_quote.is_none() {
                return Ok(false);
            }
        }
    }
    connection.execute(
        "INSERT INTO episode_fundings (event_id, episode_id, timestamp_ns, payload_json)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(event_id) DO UPDATE SET payload_json = excluded.payload_json",
        params![funding.event_id, funding.episode, funding.timestamp_ns, serialize_episode(funding)?],
    ).map_err(episode_storage_error)?;
    Ok(true)
}

fn load_fundings(
    connection: &Connection,
    episode: &str,
) -> Result<Vec<EpisodeFunding>, EpisodeStateError> {
    let mut statement = connection
        .prepare("SELECT payload_json FROM episode_fundings WHERE episode_id = ?1")
        .map_err(episode_storage_error)?;
    statement
        .query_map(params![episode], |row| row.get::<_, String>(0))
        .map_err(episode_storage_error)?
        .map(|row| deserialize_episode(&row.map_err(episode_storage_error)?, "episode funding"))
        .collect()
}

fn rebuild_funding_totals(
    connection: &Connection,
    episode: &mut Episode,
) -> Result<(), EpisodeStateError> {
    episode.long_funding = Some(Decimal::ZERO);
    episode.short_funding = Some(Decimal::ZERO);
    for funding in load_fundings(connection, &episode.id)? {
        episode.apply_funding(&funding);
    }
    Ok(())
}
