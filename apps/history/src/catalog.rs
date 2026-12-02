//! 透過具名部署身份查詢 Core 的公開目錄，確認完整品種鍵與原生路由。
//! 客戶端只向預設 Core origin 發送 Bearer，交易所讀取交由公開行情 Port。

use std::{fs, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use arb_domain::{
    AccessTokenScope, MarketChannel, MarketType, PairCatalogEntry, Subscription, Venue,
};
use serde::Deserialize;
use url::Url;

use crate::ApiError;

const CATALOG_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    name: String,
    secret_file: String,
    scopes: Vec<AccessTokenScope>,
}

#[derive(Deserialize)]
struct Page {
    items: Vec<CatalogItem>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct CatalogItem {
    symbol: String,
    #[serde(flatten)]
    entry: PairCatalogEntry,
    pub(crate) native_history_symbol: Option<String>,
}

impl CatalogItem {
    pub(crate) fn into_subscription(self) -> Subscription {
        Subscription {
            venue: self.entry.venue,
            market_type: self.entry.market_type,
            instrument: self.entry.instrument,
            channel: MarketChannel::BestBidAsk,
        }
    }
}

pub(crate) struct Catalog {
    endpoint: Url,
    client: reqwest::Client,
    bearer: String,
}

impl Catalog {
    pub(crate) fn load(origin: &str, declaration: &str) -> Result<Self> {
        let origin = Url::parse(origin)?;
        ensure!(
            matches!(origin.scheme(), "http" | "https")
                && origin.host().is_some()
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none(),
            "invalid Core origin"
        );
        let identities: Vec<Identity> = serde_json::from_slice(&fs::read(declaration)?)
            .context("invalid deployment identity manifest")?;
        let mut identities = identities
            .into_iter()
            .filter(|entry| entry.name == "history");
        let identity = identities
            .next()
            .context("missing history deployment identity")?;
        ensure!(identities.next().is_none(), "duplicate history identity");
        ensure!(
            identity.scopes == [AccessTokenScope::ReadCatalog],
            "invalid history scope"
        );
        let directory = Path::new(declaration)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let bearer = fs::read_to_string(directory.join(identity.secret_file))
            .context("could not load history identity secret")?;
        let bearer = bearer.trim().to_owned();
        ensure!(
            bearer.len() >= 32 && bearer.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid history identity secret"
        );
        Self::new(&origin, bearer)
    }

    pub(crate) fn new(origin: &Url, bearer: String) -> Result<Self> {
        Ok(Self {
            endpoint: origin.join("api/core/v1/catalog")?,
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(CATALOG_TIMEOUT)
                .build()?,
            bearer,
        })
    }

    pub(crate) async fn resolve(&self, symbol: &str) -> Result<CatalogItem, ApiError> {
        let (venue, market_type, instrument) = parse_symbol(symbol).ok_or(ApiError::new(
            400,
            "invalid_symbol",
            "請使用 venue:market_type:instrument 完整品種鍵。",
        ))?;
        tokio::time::timeout(
            CATALOG_TIMEOUT,
            self.lookup(symbol, venue, market_type, instrument),
        )
        .await
        .map_err(|_| ApiError::catalog_unavailable())?
    }

    async fn lookup(
        &self,
        symbol: &str,
        venue: Venue,
        market_type: MarketType,
        instrument: &str,
    ) -> Result<CatalogItem, ApiError> {
        let mut cursor: Option<String> = None;
        loop {
            let mut request = self
                .client
                .get(self.endpoint.clone())
                .bearer_auth(&self.bearer)
                .query(&[
                    ("venue", venue.as_str()),
                    ("market_type", market_type.as_str()),
                    ("q", instrument),
                    ("limit", "200"),
                ]);
            if let Some(cursor) = &cursor {
                request = request.query(&[("cursor", cursor)]);
            }
            let response = request
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|_| ApiError::catalog_unavailable())?;
            let page: Page = response
                .json()
                .await
                .map_err(|_| ApiError::catalog_unavailable())?;
            if let Some(item) = page
                .items
                .into_iter()
                .find(|item| item.symbol == symbol && item.entry.identity() == symbol)
            {
                return Ok(item);
            }
            cursor = page.cursor;
            if cursor.is_none() {
                return Err(ApiError::new(404, "unknown_pair", "目錄中沒有這個品種。"));
            }
        }
    }
}

pub(crate) fn parse_symbol(symbol: &str) -> Option<(Venue, MarketType, &str)> {
    let mut fields = symbol.splitn(3, ':');
    let venue = Venue::deserialize(
        serde::de::value::StrDeserializer::<serde::de::value::Error>::new(fields.next()?),
    )
    .ok()?;
    let market = MarketType::deserialize(serde::de::value::StrDeserializer::<
        serde::de::value::Error,
    >::new(fields.next()?))
    .ok()?;
    let instrument = fields.next().filter(|value| !value.is_empty())?;
    Some((venue, market, instrument))
}
