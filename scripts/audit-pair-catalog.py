#!/usr/bin/env python3
"""Compare supported official pair catalogs with the local SQLite last-known-good cache."""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sqlite3
import sys
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable
from urllib.parse import urlencode


DEFAULT_TIMEOUT = 60
BINANCE_TIMEOUT = 180


@dataclass(frozen=True)
class Scope:
    venue: str
    market_type: str
    instruments: frozenset[str]

    @property
    def name(self) -> str:
        return f"{self.venue}/{self.market_type}"


def request_json(
    url: str,
    *,
    params: dict[str, str] | None = None,
    body: dict[str, str] | None = None,
    timeout: int = DEFAULT_TIMEOUT,
) -> Any:
    if params:
        url = f"{url}?{urlencode(params)}"
    command = [
        "curl",
        "--http1.1",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--retry",
        "2",
        "--retry-all-errors",
        "--retry-delay",
        "1",
        "--max-time",
        str(timeout),
        "--header",
        "Accept: application/json",
        "--header",
        "User-Agent: arbitern-pair-catalog-audit/1.0",
    ]
    if body is not None:
        command.extend(
            [
                "--header",
                "Content-Type: application/json",
                "--request",
                "POST",
                "--data",
                json.dumps(body, separators=(",", ":")),
            ]
        )
    command.append(url)
    try:
        result = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
            timeout=timeout + 10,
        )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"请求超过 {timeout} 秒") from error
    if result.returncode != 0:
        reason = result.stderr.strip() or f"curl 退出码 {result.returncode}"
        raise RuntimeError(reason)
    return json.loads(result.stdout)


def aster_scopes() -> list[Scope]:
    futures = request_json("https://fapi.asterdex.com/fapi/v3/exchangeInfo")
    spot = request_json("https://sapi.asterdex.com/api/v3/exchangeInfo")
    return [
        Scope(
            "aster",
            "futures",
            frozenset(
                row["symbol"]
                for row in futures["symbols"]
                if row.get("status") == "TRADING"
                and (row.get("contractType") or "").endswith("PERPETUAL")
            ),
        ),
        Scope(
            "aster",
            "spot",
            frozenset(
                row["symbol"]
                for row in spot["symbols"]
                if row.get("status") == "TRADING"
                and not (row.get("symbol") or "").startswith("TEST")
            ),
        ),
    ]


def binance_scopes() -> list[Scope]:
    spot = request_json(
        "https://api.binance.com/api/v3/exchangeInfo",
        params={"symbolStatus": "TRADING", "showPermissionSets": "false"},
        timeout=BINANCE_TIMEOUT,
    )["symbols"]
    futures = request_json(
        "https://fapi.binance.com/fapi/v1/exchangeInfo", timeout=BINANCE_TIMEOUT
    )["symbols"]
    equities = request_json(
        "https://www.binance.com/bapi/equity/v2/public/equity/symbol/get-exchange-info",
        timeout=BINANCE_TIMEOUT,
    )["data"]["syms"]
    tokenised = request_json(
        "https://www.binance.com/bapi/asset/v2/public/asset/asset/get-tokenised-asset",
        timeout=BINANCE_TIMEOUT,
    )["data"]
    trading_spot = [row for row in spot if row.get("status") == "TRADING"]
    equity_symbols = {row["s"] for row in equities}
    tokenised_symbols = {row["uq"] for row in tokenised}
    return [
        Scope(
            "binance",
            "spot",
            frozenset(row["symbol"] for row in trading_spot),
        ),
        Scope(
            "binance",
            "cross_margin",
            frozenset(
                row["symbol"]
                for row in trading_spot
                if row.get("isMarginTradingAllowed") is True
            ),
        ),
        Scope(
            "binance",
            "usdm_futures",
            frozenset(
                row["symbol"]
                for row in futures
                if row.get("status") == "TRADING"
                and (row.get("contractType") or "").endswith("PERPETUAL")
            ),
        ),
        Scope(
            "binance",
            "stock",
            frozenset(equity_symbols & tokenised_symbols),
        ),
    ]


def bitget_scopes() -> list[Scope]:
    endpoint = "https://api.bitget.com/api/v3/market/instruments"

    def instruments(category: str) -> frozenset[str]:
        response = request_json(endpoint, params={"category": category})
        if response.get("code") != "00000":
            raise RuntimeError(f"Bitget {category}: {response.get('msg')}")
        return frozenset(
            row["symbol"] for row in response["data"] if row.get("status") == "online"
        )

    return [
        Scope("bitget", "spot", instruments("SPOT")),
        Scope("bitget", "futures", instruments("USDT-FUTURES")),
    ]


def bybit_scopes() -> list[Scope]:
    endpoint = "https://api.bybit.com/v5/market/instruments-info"

    def instruments(category: str) -> frozenset[str]:
        cursor = ""
        output: set[str] = set()
        while True:
            params = {"category": category, "limit": "1000"}
            if cursor:
                params["cursor"] = cursor
            response = request_json(endpoint, params=params)
            if response.get("retCode") != 0:
                raise RuntimeError(f"Bybit {category}: {response.get('retMsg')}")
            result = response["result"]
            output.update(
                row["symbol"] for row in result["list"] if row.get("status") == "Trading"
            )
            next_cursor = result.get("nextPageCursor") or ""
            if not next_cursor or next_cursor == cursor:
                return frozenset(output)
            cursor = next_cursor

    return [
        Scope("bybit", "spot", instruments("spot")),
        Scope("bybit", "futures", instruments("linear")),
    ]


def gate_scopes() -> list[Scope]:
    base = "https://api.gateio.ws/api/v4"
    spot = request_json(f"{base}/spot/currency_pairs")
    futures = request_json(f"{base}/futures/usdt/contracts")
    stock: list[dict[str, Any]] = []
    page = 1
    while True:
        rows = request_json(
            f"{base}/stock/symbols/detail",
            params={"exchange": "us", "page": str(page), "page_size": "500"},
        )["data"]["list"]
        stock.extend(rows)
        if len(rows) < 500:
            break
        page += 1
    return [
        Scope(
            "gate",
            "spot",
            frozenset(row["id"] for row in spot if row.get("trade_status") == "tradable"),
        ),
        Scope(
            "gate",
            "futures",
            frozenset(row["name"] for row in futures if row.get("in_delisting") is not True),
        ),
        Scope(
            "gate",
            "stock",
            frozenset(
                row["symbol"]
                for row in stock
                if row.get("quote_currency") == "USD"
                and row.get("settlement_currency") == "USD"
            ),
        ),
    ]


def gate_cross_ex_scopes() -> list[Scope]:
    rows = request_json("https://api.gateio.ws/api/v4/crossex/rule/symbols")
    exchanges = {"BINANCE", "BYBIT", "OKX", "KRAKEN", "GATE", "HYPERLIQUID", "DERIBIT"}
    quotes = {"USDT", "USDC", "USD1", "FDUSD", "USDE", "USD", "U"}
    output: dict[str, set[str]] = {"spot": set(), "futures": set()}
    for row in rows:
        if row.get("state") != "live" or row.get("delist_time") != "0":
            continue
        parts = (row.get("symbol") or "").split("_")
        if len(parts) != 4 or parts[0] not in exchanges or parts[3] not in quotes:
            continue
        if parts[1] == "SPOT" and row.get("business_type") == "SPOT":
            output["spot"].add(row["symbol"])
        elif parts[1] == "FUTURE" and row.get("business_type") == "FUTURE":
            output["futures"].add(row["symbol"])
    return [
        Scope("gate_cross_ex", market_type, frozenset(instruments))
        for market_type, instruments in output.items()
    ]


def hyperliquid_scopes() -> list[Scope]:
    endpoint = "https://api.hyperliquid.xyz/info"
    spot = request_json(endpoint, body={"type": "spotMetaAndAssetCtxs"})[0]
    dexes = request_json(endpoint, body={"type": "perpDexs"})
    metas = request_json(endpoint, body={"type": "allPerpMetas"})
    if len(dexes) != len(metas):
        raise RuntimeError(
            f"Hyperliquid perpDexs/allPerpMetas length mismatch: {len(dexes)} != {len(metas)}"
        )
    futures: set[str] = set()
    for index, meta in enumerate(metas):
        if index > 0 and dexes[index] is None:
            raise RuntimeError(f"Hyperliquid named perp metadata {index} omitted DEX identity")
        futures.update(
            row["name"] for row in meta["universe"] if row.get("isDelisted") is not True
        )
    return [
        Scope(
            "hyperliquid",
            "spot",
            frozenset(
                row["name"]
                for row in spot["universe"]
                if row.get("isDelisted") is not True
            ),
        ),
        Scope("hyperliquid", "futures", frozenset(futures)),
    ]


def kraken_scopes() -> list[Scope]:
    endpoint = "https://api.kraken.com/0/public/AssetPairs"
    regular = request_json(endpoint)
    tokenised = request_json(endpoint, params={"aclass_base": "tokenized_asset"})
    if regular.get("error") or tokenised.get("error"):
        raise RuntimeError(f"Kraken Spot: {regular.get('error') or tokenised.get('error')}")
    spot_rows = list(regular["result"].values()) + list(tokenised["result"].values())
    futures = request_json("https://futures.kraken.com/derivatives/api/v3/instruments")
    return [
        Scope(
            "kraken",
            "spot",
            frozenset(
                row["altname"]
                for row in spot_rows
                if row.get("status") in {"online", "reduce_only"}
            ),
        ),
        Scope(
            "kraken",
            "futures",
            frozenset(
                row["symbol"]
                for row in futures["instruments"]
                if row.get("type") == "flexible_futures" and row.get("tradeable") is True
            ),
        ),
    ]


def okx_scopes() -> list[Scope]:
    endpoint = "https://www.okx.com/api/v5/public/instruments"

    def rows(instrument_type: str) -> list[dict[str, Any]]:
        response = request_json(endpoint, params={"instType": instrument_type})
        if response.get("code") != "0":
            raise RuntimeError(f"OKX {instrument_type}: {response.get('msg')}")
        return response["data"]

    spot = frozenset(row["instId"] for row in rows("SPOT") if row.get("state") == "live")
    swap = frozenset(
        row["instId"]
        for row in rows("SWAP")
        if row.get("state") == "live" and row.get("ctType") != "inverse"
    )
    return [
        Scope("okx", "spot", spot),
        Scope("okx", "cross_margin", spot),
        Scope("okx", "swap", swap),
    ]


COLLECTORS: dict[str, Callable[[], list[Scope]]] = {
    "aster": aster_scopes,
    "binance": binance_scopes,
    "bitget": bitget_scopes,
    "bybit": bybit_scopes,
    "gate": gate_scopes,
    "gate_cross_ex": gate_cross_ex_scopes,
    "hyperliquid": hyperliquid_scopes,
    "kraken": kraken_scopes,
    "okx": okx_scopes,
}


def default_database() -> Path:
    if data_dir := os.environ.get("ARBITERN_CONTROL_DATA_DIR"):
        return Path(data_dir) / "control/ledger.sqlite3"
    if xdg_data := os.environ.get("XDG_DATA_HOME"):
        return Path(xdg_data) / "arbitern/control/ledger.sqlite3"
    return Path.home() / ".local/share/arbitern/control/ledger.sqlite3"


def load_cached(connection: sqlite3.Connection, scope: Scope) -> set[str]:
    return {
        row[0]
        for row in connection.execute(
            "SELECT instrument FROM pair_catalog_entries WHERE venue = ? AND market_type = ?",
            (scope.venue, scope.market_type),
        )
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--database", type=Path, default=default_database())
    parser.add_argument(
        "--venue",
        action="append",
        choices=sorted(COLLECTORS),
        help="只审计指定物理目录源；可重复传入。",
    )
    args = parser.parse_args()
    if not args.database.is_file():
        parser.error(f"SQLite 文件不存在：{args.database}")

    selected = args.venue or list(COLLECTORS)
    scopes: list[Scope] = []
    errors: list[tuple[str, str]] = []
    # 与应用刷新器相同，最多并发两个公开目录，避免代理层大响应互相阻塞。
    with ThreadPoolExecutor(max_workers=min(2, len(selected))) as executor:
        futures = {executor.submit(COLLECTORS[name]): name for name in selected}
        for future in as_completed(futures):
            name = futures[future]
            try:
                scopes.extend(future.result())
            except Exception as error:  # noqa: BLE001 - operator tool reports every venue failure.
                errors.append((name, str(error)))

    connection = sqlite3.connect(f"file:{args.database}?mode=ro", uri=True)
    missing_total = 0
    print("范围                                      官方支持    SQLite    缺失    旧缓存")
    print("-" * 78)
    for scope in sorted(scopes, key=lambda item: item.name):
        cached = load_cached(connection, scope)
        missing = sorted(scope.instruments - cached)
        stale = cached - set(scope.instruments)
        missing_total += len(missing)
        print(
            f"{scope.name:<40} {len(scope.instruments):>8} {len(cached):>9} "
            f"{len(missing):>7} {len(stale):>9}"
        )
        if missing:
            preview = ", ".join(missing[:30])
            suffix = " …" if len(missing) > 30 else ""
            print(f"  缺失：{preview}{suffix}")

    for venue, error in sorted(errors):
        print(f"{venue}: 官方目录读取失败：{error}", file=sys.stderr)
    if errors:
        return 2
    if missing_total:
        print(f"审计失败：共有 {missing_total} 个官方支持 instrument 尚未进入 SQLite。")
        return 1
    print(f"审计通过：{len(scopes)} 个产品范围没有发现官方支持 instrument 漏采。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
