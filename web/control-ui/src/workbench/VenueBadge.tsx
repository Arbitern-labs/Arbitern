//! 交易所与币种图标（方案 A2 的 .vb / .cav）：顶栏总余额、状态栏、自选列表、详情与设置页共用。
//! 只负责按交易所给出图片，不负责连接状态；Gate CrossEx 与 Gate 共用一张图。
import type { Venue } from "../api/contracts";
import aster from "../assets/exchanges/aster.webp";
import binance from "../assets/exchanges/binance.webp";
import bitget from "../assets/exchanges/bitget.webp";
import bybit from "../assets/exchanges/bybit.webp";
import gate from "../assets/exchanges/gate.webp";
import hyperliquid from "../assets/exchanges/hyperliquid.webp";
import kraken from "../assets/exchanges/kraken.svg";
import okx from "../assets/exchanges/okx.webp";
import btc from "../assets/coins/btc.svg";
import doge from "../assets/coins/doge.svg";
import eth from "../assets/coins/eth.svg";
import pepe from "../assets/coins/pepe.svg";
import sol from "../assets/coins/sol.svg";
import usdc from "../assets/coins/usdc.svg";
import usdt from "../assets/coins/usdt.svg";
import { t } from "../i18n";

export const VENUE_IMAGES: Record<Venue, string> = {
  binance, okx, bybit, bitget, gate, gate_cross_ex: gate, hyperliquid, aster, kraken,
};

/** size：空为 22px，xs 16px，sm 22px，md 28px，lg 36px，xl 52px（见 proto.css 的 .vb）。 */
export function VenueBadge({ venue, size = "", alt = "" }: { venue: Venue; size?: "" | "xs" | "sm" | "md" | "lg" | "xl"; alt?: string }) {
  return <img className={`vb ${size}`} src={VENUE_IMAGES[venue]} alt={alt} draggable={false} />;
}

/** 市场 id（如 binance-futures、gate-crossex-futures）所属的交易所；认不出时为 null。 */
export function venueOfMarket(market: string): Venue | null {
  if (market.startsWith("gate-crossex")) return "gate_cross_ex";
  const v = market.split("-")[0];
  return v in VENUE_IMAGES ? (v as Venue) : null;
}

/** 腿的产品简称：现货 / 合约 / 股票；tiny 时用一个字（现 / 永 / 股），给自选列表这种窄处。 */
export function productShort(market: string, tiny = false): string {
  if (market.endsWith("-spot")) return tiny ? t("现") : t("现货");
  if (market.endsWith("-stock")) return tiny ? t("股") : t("股票");
  return tiny ? t("永") : t("合约");
}

/** 按市场画交易所图标；认不出的市场不画。 */
export function MarketBadge({ market, size = "xs" }: { market: string; size?: "" | "xs" | "sm" | "md" | "lg" | "xl" }) {
  const v = venueOfMarket(market);
  return v ? <VenueBadge venue={v} size={size} /> : null;
}

const COINS: Record<string, string> = { BTC: btc, ETH: eth, SOL: sol, PEPE: pepe, DOGE: doge, USDT: usdt, USDC: usdc };

/** 币种图标（开源图标集，见 assets/coins/LICENSE）；没有图标的币用前 4 个字母。 */
export function CoinIcon({ base, size = "" }: { base: string; size?: "" | "lg" }) {
  const key = base.toUpperCase();
  return COINS[key]
    ? <img className={`cav ${size}`} src={COINS[key]} alt="" draggable={false} />
    : <span className={`cav fallback ${size}`} aria-hidden="true">{key.slice(0, 4)}</span>;
}

/** 价差的币种图标：异币比值叠两个，其余一个。 */
export function PairIcon({ a, b, size = "" }: { a: string; b: string; size?: "" | "lg" }) {
  return <span className={`coin-stack ${size}`} aria-hidden="true"><CoinIcon base={a} size={size} />{a.toUpperCase() !== b.toUpperCase() ? <CoinIcon base={b} size={size} /> : null}</span>;
}
