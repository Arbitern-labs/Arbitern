#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if (( $# != 0 )); then
  echo "usage: $0" >&2
  exit 2
fi

failed=0

require_literal() {
  local file="$1"
  local literal="$2"
  if ! rg -Fq "$literal" "$file"; then
    echo "execution contract violation: missing '$literal' in $file" >&2
    failed=1
  fi
}

forbid_literal() {
  local description="$1"
  local literal="$2"
  shift 2
  local matches
  matches="$(rg -n -F "$literal" "$@" || true)"
  if [[ -n "$matches" ]]; then
    echo "execution contract violation: $description" >&2
    echo "$matches" >&2
    failed=1
  fi
}

# One worker wakes on the two market Watch streams, a steady signal or the 333ms fallback, and
# takes the exact pair lock. After the
# execution futures return, the normal result batch is emitted inside the lock, then the lock is
# released before follow-up observations. Engine and Adapter tests cover quantity and venue rules.
require_literal crates/engine/src/hedging_runtime.rs 'changed = long_updates.changed()'
require_literal crates/engine/src/hedging_runtime.rs 'changed = short_updates.changed()'
require_literal crates/engine/src/hedging_runtime.rs '.try_acquire('
require_literal crates/engine/src/hedging_runtime/executor.rs '.execute_pair('
require_literal crates/engine/src/hedging_runtime.rs 'let _ = self.locks.release(&lock).await;'
require_literal crates/engine/src/hedging_runtime/executor.rs 'self.trade_logs.emit_normal_result('
require_literal crates/engine/src/hedging_runtime.rs 'validate_runtime_strategy('
require_literal crates/engine/src/hedging_runtime.rs 'CARD_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(333)'
require_literal crates/engine/src/hedging_runtime.rs 'self.execute_target(record).await'

# The Tick-to-place slice must stay in memory. It must not call control state, SQLite, the log
# queue, or a repair handoff while deciding or submitting a normal pair.
# The slice is delimited by explicit markers so it stays correct when code around it moves.
hot_path_file="$(rg -l 'execution-contract: hot-path-begin' apps crates)"
if [[ "$(printf '%s\n' "$hot_path_file" | grep -c .)" -ne 1 ]]; then
  echo "execution contract violation: expected exactly one hot-path-begin marker, found: $hot_path_file" >&2
  exit 1
fi
hot_path_source="$(sed -n '/execution-contract: hot-path-begin/,/execution-contract: hot-path-end/p' "$hot_path_file")"
if ! printf '%s\n' "$hot_path_source" | grep -q 'execution-contract: hot-path-end'; then
  echo "execution contract violation: hot-path-end marker missing after hot-path-begin" >&2
  exit 1
fi
hot_path_storage_matches="$(printf '%s\n' "$hot_path_source" | rg -n \
  'ControlStatePort|load_hedging|load_strategy|write_hedging_target|NumericFormula::parse|SQLite|try_emit_batch|PairRepairJob|\.enqueue\(|repairs\.|wake\.notify|\.try_send\(' || true)"
if [[ -n "$hot_path_storage_matches" ]]; then
  echo "execution contract violation: Tick-to-place touches storage, log queue, or repair" >&2
  echo "$hot_path_storage_matches" >&2
  failed=1
fi

if printf '%s\n' "$hot_path_source" | rg -n 'tokio::time::(interval|interval_at|sleep)[[:space:]]*\('; then
  echo "execution contract violation: the executor sleeps while it holds the pair lock" >&2
  failed=1
fi

# The event publisher is reached only from the unlocked portion of Tick and repair. The executor
# runs entirely inside the lock, so it may only stage judgements.
event_publish_calls='event_publisher[[:space:]]*\(|publish_judgement|\.publish(_with_notification)?[[:space:]]*\(|\.(card_at|record_drops)[[:space:]]*\(|(publisher|events)\.card[[:space:]]*\('
if printf '%s\n' "$hot_path_source" | rg -n "$event_publish_calls"; then
  echo "execution contract violation: executor event publication before unlocking" >&2
  failed=1
fi
if sed -n '/async fn evaluate_tick(/,/^struct ThresholdMonitor/p' crates/engine/src/hedging_runtime.rs | EVENT_PUBLISH_CALLS="$event_publish_calls" awk '
  BEGIN { calls = ENVIRON["EVENT_PUBLISH_CALLS"] }
  /async fn evaluate_tick\(/ { unlocked = 0 }
  /self.locks.release\(&lock\)/ { unlocked = 1 }
  /async fn evaluate_locked\(/ { unlocked = 0 }
  $0 ~ calls && !unlocked { print; bad = 1 }
  END { exit !bad }
'; then
  echo "execution contract violation: Tick event publication before unlocking" >&2
  failed=1
fi

repair_file=crates/engine/src/repair_runtime.rs
if awk '
  /^    (pub\(crate\) )?async fn / {
    held = /fn (execute_forced_close|inspect_started_job)\(/
    forced_loop = /fn run_forced_closes\(/
  }
  forced_loop && /let Some\(lock\) =/ { forced = 1 }
  forced && /self.locks.release\(&lock\)/ { forced = 0 }
  held || forced
' "$repair_file" | rg -n "$event_publish_calls"; then
  echo "execution contract violation: repair event publication before unlocking" >&2
  failed=1
fi

if rg -n "$event_publish_calls" crates/engine/src/repair_runtime/manual_close.rs; then
  echo "execution contract violation: direct event publication from manual close" >&2
  failed=1
fi
require_literal crates/engine/src/core_events.rs 'self.tx.try_send('

# Forced compensation is derived from private facts, and card persistence has an independent
# owner. No storage failure may prevent original-order queries on the next scan.
require_literal crates/engine/src/card_state.rs 'async fn run_card_persistence('
require_literal crates/engine/src/repair_runtime.rs 'async fn execute_forced_close('
require_literal crates/engine/src/card_forced_close.rs 'ForcedFillAllocationFact'
require_literal crates/engine/src/card_forced_close.rs 'single_leg = true'
require_literal crates/engine/src/hedging_runtime/executor.rs 'if !single_leg'

# The independent scanner runs at 333ms, queries the original pending order after the shared
# product confirmation delay (4.8 seconds, CrossEx 600ms), and is the only recurring owner of explicit reduce-only repair.
require_literal crates/engine/src/repair_runtime.rs 'REPAIR_INTERVAL: Duration = Duration::from_millis(333)'
require_literal crates/engine/src/repair_runtime.rs 'tokio::time::interval(REPAIR_INTERVAL)'
require_literal crates/engine/src/repair_runtime.rs 'recovery.query_order(&pending.locator)'
require_literal crates/engine/src/repair_runtime.rs 'close_only: true'
require_literal crates/engine/src/repair_runtime.rs '.execute_single('
require_literal crates/engine/src/order_confirmation.rs 'CARD_ORDER_CHECK_DELAY: Duration = Duration::from_millis(4800)'
# An order without a result blocks new ones. It is queried by its original ID, never resubmitted.
require_literal crates/engine/src/hedging_runtime/executor.rs 'active_strategy_orders(id).await'
require_literal crates/engine/src/hedging_runtime/executor.rs 'CardPhase::Active | CardPhase::Abnormal if waiting'
require_literal crates/engine/src/hedging_runtime/executor.rs 'CardPhase::Reducing if closing == [true; 2]'
forbid_literal "resubmitting an unresolved order is forbidden" 'execute_retry(' crates/engine/src
# Only an order for the difference between the legs is a market order.
require_literal crates/engine/src/hedging_runtime/executor.rs 'if legs.market {'
forbid_literal "ordinary card orders must carry a worst price" 'OrderType::Market' \
  crates/engine/src/hedging_runtime/executor.rs

# Strategy card accounting reset is delayed bookkeeping only; Episode or account totals do not authorize a
# normal order. The native strategy families and their pre-trade/ratio planners remain in the
# Engine path, while product-specific order encoding stays in each Adapter.
require_literal crates/engine/src/strategy_positions.rs 'pub async fn settle_cards('
require_literal crates/engine/src/strategy_positions.rs 'closing_cards.contains(&id)'
require_literal crates/adapters/control-api/src/control_api_card.rs '.close_card(&id)'
require_literal crates/engine/src/hedging_runtime/card_commands.rs 'self.state.close_hedging(id).await?'
require_literal crates/adapters/sqlite/src/card_commands.rs 'hedging.quantity = rust_decimal::Decimal::ZERO;'
require_literal crates/adapters/sqlite/src/card_commands.rs 'hedging.status = HedgingStatus::ReduceOnly;'
require_literal crates/engine/src/hedging_runtime.rs 'reason: "explicit-close"'
require_literal crates/engine/src/position_convergence.rs 'check_opening_margin('
require_literal crates/engine/src/execution_helpers.rs 'card.execution_error = Some(message)'
require_literal crates/engine/src/hedging_runtime/executor.rs 'crate::plan_card_rebalance('
require_literal crates/engine/src/hedging_runtime/executor.rs 'is_ratio_strategy(&hedging.strategy)'
require_literal crates/engine/src/position_convergence.rs 'pub async fn execute_pair('
require_literal crates/engine/src/position_convergence.rs 'pub async fn execute_single('
require_literal crates/engine/src/position_convergence.rs 'begin_order_intent('

# Clock and adaptive source-time structure are guarded by their owning modules. The application
# calibration task is asynchronous; an offset beyond the 2222ms bound cancels the runtime.
require_literal crates/engine/src/card_books.rs 'samples.len() == 100'
require_literal crates/adapters/polling/src/clock.rs 'pub const MAX_CLOCK_OFFSET_MS: i64 = 2_222'
require_literal crates/adapters/polling/src/clock.rs 'async fn ntp_preflight() -> bool'
require_literal apps/arb-engine/src/clock_runtime.rs 'shutdown.cancel()'

# These names represented retired execution contracts and must not return to the production
# orchestration. `single_round` is ignored on legacy reads, so this guard is scoped
# to the strategy/runtime implementation rather than the Domain schema and migration fixtures.
forbid_literal "legacy batch execution marker is forbidden" 'begin_batch(' \
  apps/arb-engine/src crates/engine/src
forbid_literal "single-round execution gate is forbidden" 'single_round' \
  crates/engine/src/hedging_runtime.rs crates/engine/src/hedging_runtime/executor.rs \
  crates/engine/src/repair_runtime.rs crates/engine/src/position_convergence.rs \
  crates/engine/src/pair_execution.rs
forbid_literal "Episode must not gate normal Tick execution" 'episode_entry_ready(' \
  crates/engine/src/hedging_runtime.rs crates/engine/src/position_convergence.rs
forbid_literal "retired 150ms repair contract is forbidden" '150ms' \
  crates/engine/src/hedging_runtime.rs crates/engine/src/hedging_runtime/executor.rs \
  crates/engine/src/repair_runtime.rs crates/engine/src/position_convergence.rs \
  crates/engine/src/pair_execution.rs

# Manual full close is background-owned and protects residual ownership from delayed reset.
require_literal crates/domain/src/control.rs 'pub fn is_manual_close('
require_literal crates/engine/src/hedging_runtime.rs 'if record.state.hedging.status == HedgingStatus::ReduceOnly'
require_literal crates/engine/src/repair_runtime/manual_close.rs 'closing_pending |= !owner.opening;'
require_literal crates/engine/src/repair_runtime/manual_close.rs 'close_only: true'
require_literal crates/engine/src/repair_runtime/manual_close.rs 'self.query_pending_orders(record).await;'
require_literal crates/engine/src/strategy_positions.rs 'closing_cards.contains(&id)'

require_literal crates/engine/src/repair_runtime/manual_close.rs 'self.finish_manual_close(record, judgements).await?'
require_literal crates/engine/src/repair_runtime/manual_close.rs 'supervisor.reconcile_now().await?'
require_literal crates/engine/src/strategy_positions.rs '!order_retired(&state, order)'

# The state tree is what the owner reviews. Every reason the executor gives for not trading must be
# in it, and every test it cites must exist, so a behaviour change cannot leave it behind.
state_tree=docs/state-machine.html
while read -r reason; do
  require_literal "$state_tree" "\"$reason\""
done < <(rg -o --no-filename --no-line-number '(idle\(|reason: |\{ |^ +)"[a-z]+(-[a-z]+)+"' \
  crates/engine/src/hedging_runtime/executor.rs | rg -o '[a-z]+(-[a-z]+)+' | sort -u)
while read -r name; do
  if ! rg -q "fn $name\\(" crates/engine; then
    echo "state tree cites a missing test: $name" >&2
    failed=1
  fi
done < <(rg -o --no-filename --no-line-number '"test":\[[^]]*\]' "$state_tree" | rg -o '[a-z0-9]+(_[a-z0-9]+)+' | sort -u)

if (( failed != 0 )); then
  exit 1
fi

echo "execution contract check passed: Watch-driven pair execution, in-memory hot path, 333ms confirmation scan, and explicit reduce-only repair are structurally present"
