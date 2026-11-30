# Astro v1.8.16 venue matrix (read-only bytecode audit)

Input: generated readable disassembly under /tmp\/astro-bytecode-study, plus fresh object-boilerplate dumps from the v1.8.16 .jsc files. Evidence references use readable-disassembly line number, then the bytecode offset shown on that line. "Unconfirmed" means the inspected monitor/trade module did not expose that field; no exchange-default behavior is inferred.

## Market data monitors

| requested monitor | public WS channel / subscription | depth actually consumed | strategy emit gate | event time fields | evidence |
|---|---|---|---|---|---|
| Binance future | <symbol>@depth5@100ms | top of normalized book (dList[0]); depth5 stream | Date.now() - emitTs > 30 ms | root T, then E, then Date.now() | monitor__binance-future-monitor.readable.txt:874-885 (subscription); :1424-1452 (top/emit/time), offsets ~557-608 |
| Binance spot | <symbol>@depth@100ms diff stream; REST bootstrap /api/v3/depth?...limit=100 | top of normalized book after applying diff updates; bootstrap limit 100 | >30 ms from emitTs | E, then Date.now() | monitor__binance-spot-monitor.readable.txt:2497-2505,2642-2677,2926-2968,2984-3018; offsets ~200-250, 607-705 |
| OKX books | books5 | top of normalized book; source channel is books5 (top five) | >30 ms from emitTs | per-entry ts (parseInt); initial/fallback Date.now() | monitor__okx-books-monitor.readable.txt:1335 (channel), :1542-1657 (asks/bids/top/emit/time), offsets ~227, 780-1054 |
| Bybit future | orderbook.50.<symbol> | top of normalized book (dList[0]) from level arrays | >30 ms from emitTs | cts, then ts, then Date.now() | monitor__bybit-future-monitor.readable.txt:454-460,1066-1102,1197-1283, offsets ~413, 619-670 |
| Bybit spot | orderbook.50.<symbol> | top of normalized book (dList[0]) from level arrays | >30 ms from emitTs | cts, then ts, then Date.now() | monitor__bybit-spot-monitor.readable.txt:602-714,1066-1108,1191-1277, offsets ~25/349-448, 567-617 |
| Bitget books | runtime subscribedTopics args; fixed channel literal/top depth not exposed in this monitor dump | top of normalized book (dList[0]); no fixed N confirmed | >30 ms from emitTs; MULTI_DATA_LOG_THROTTLE_MS is diagnostic logging only | item ts, parsed; missing timestamp falls back to literal 0 | monitor__bitget-books-monitor.readable.txt:1259-1289,1377-1412,1610-1743, offsets ~508, 614-1151 |
| Gate future | handler accepts futures.book_ticker / event=update | best bid and best ask only; one level each, not N-depth | >30 ms from emitTs | result/root t, else Date.now() | monitor__gate-future-monitor.readable.txt:1420-1703,3197, offsets ~795-840, 2509 |
| Gate spot | handler accepts spot.book_ticker | best bid and best ask only; one level each, not N-depth | >30 ms from emitTs | result/root t, else Date.now() | monitor__gate-spot-monitor.readable.txt:1225-1468,2378, offsets ~641-685, 1907 |
| Hyperliquid | l2Book, subscription payload {method, subscription:{coin}} | level arrays are normalized and only best dList[0] is used; no fixed depth N exposed | no emitTs gate found in handler; one strategy event per accepted l2Book update | data.time, else Date.now() | monitor__hl-books-monitor.readable.txt:2390-2402,3774-4032, offsets ~1577 onward |
| Aster future | <symbol>@depth5@100ms | top of normalized book (dList[0]) | >30 ms from emitTs | root T, then E, then Date.now() | monitor__aster-future-monitor.readable.txt:728-745,1090-1269, offsets ~20-446 |
| Aster spot | <symbol>@depth5@100ms | top of normalized book (dList[0]) | >30 ms from emitTs | root T, then E, then Date.now() | monitor__aster-spot-monitor.readable.txt:922-930,1262-1460, offsets ~20-466 |

## Trade modules

All seven overlapping venues were inspected. The order type below is the value constructed by the trade module. IOC is recorded only when the request object explicitly contains it.

| venue / functions | actual request order type | IOC / TIF sent | evidence |
|---|---|---|---|
| Binance future — binanceFutureTrade | MARKET | no IOC/TIF field in the request query | trade__binance-future-trade.readable.txt:1199 (offset 1296, literal &type=MARKET&quantity=) |
| Binance spot — binanceSpotTrade | MARKET for isolated and cross paths | no IOC/TIF field in either request query | trade__binance-spot-trade.readable.txt:1277 (offset 1553, &type=MARKET); :1493 (offset 2167, &type=MARKET&quantity=) |
| OKX — OKXSpotTrade, OKXFutureTrade | market (ordType: "market") | no IOC/TIF field in the inspected order object | trade__okx-trade.readable.txt:1367-1463,2109-2173; fresh object dump /tmp/okx-dump-new.txt:2959-2972 (ordType=market), :4223-4233 (future object) |
| Bybit — bybitFutureTrade, bybitSpotTrade | Market (orderType: "Market") | no IOC/TIF field in the inspected order object | trade__bybit-trade.readable.txt:1374-1395,1534-1596; fresh object dump /tmp/bybit-trade-dump-new.txt:2905-2914 |
| Bitget — bitgetSpotTrade, bitgetFutureTrade | market (orderType: "market") | spot/margin path deletes force; futures request has no force; no explicit IOC | trade__bitget-trade.readable.txt:1159-1201,1908-1930; fresh object dump /tmp/bitget-trade-dump-new.txt:2371-2387,3703-3723 |
| Gate — gateSpotTrade, gateFutureTrade | market (type: "market") | explicit IOC: spot time_in_force: "ioc"; future tif: "ioc" | trade__gate-trade.readable.txt:1790-1805,2575-2649; fresh object dump /tmp/gate-trade-dump-new.txt:3454-3469 (spot), :4844-4862 (future) |
| Hyperliquid — hlFutureTrade, hlSpotTrade through hlTrade | order_type is constructed as limit variant (not market) | IOC not exposed as a literal in this module dump; nested variant is not expanded to a confirmed TIF, so leave IOC unconfirmed | trade__hl-trade.readable.txt:1298-1422; fresh object dump /tmp/hl-rec3.txt:2245-2247 shows order_type and limit |
| Aster — asterFutureTrade, asterSpotTrade | MARKET (type: "MARKET") | no IOC/TIF field shown in either request object | source `SourceCode/astro/releases/v1.8.16/extracted/astro-core/src/trade/aster-trade.jsc`; `trade__aster-trade.readable.txt:997-1012` (`asterFutureTrade`, object literal offset 937) and `:1657-1670` (`asterSpotTrade`, object literal offset 1186); object literal contains `type: MARKET` at generated dump offsets 2050 and 3143 |

### Scope limits

- Kraken is absent from the v1.8.16 monitor/trade set inspected here.
- Bitget monitor channel/top depth is runtime-configured through subscribedTopics; the requested monitor and bitget-books-symbol were not used to infer a standard channel.
- No exchange documentation or runtime/network behavior was used to fill gaps.


## Reproduction

Use this directory's `dump.py` with `ASTRO_NODE` pointing to Node v23.11.1 and the corresponding original `src/<monitor-or-trade>.jsc`; it expands ObjectBoilerplateDescription constants as well as function bytecode. The `/tmp` paths above identify this run's raw intermediate output; the original module path, function, bytecode offset and literal are the reproducible evidence. No raw bytecode or runtime files are committed.
