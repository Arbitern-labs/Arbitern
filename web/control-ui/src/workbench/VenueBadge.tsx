//! 交易所图标（方案 A2 的 .vb 圆角方块图片）：顶栏总余额、状态栏与设置页共用。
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

export const VENUE_IMAGES: Record<Venue, string> = {
  binance, okx, bybit, bitget, gate, gate_cross_ex: gate, hyperliquid, aster, kraken,
};

/** size：空为 22px，xs 16px，sm 22px，md 28px，lg 36px，xl 52px（见 proto.css 的 .vb）。 */
export function VenueBadge({ venue, size = "", alt = "" }: { venue: Venue; size?: "" | "xs" | "sm" | "md" | "lg" | "xl"; alt?: string }) {
  return <img className={`vb ${size}`} src={VENUE_IMAGES[venue]} alt={alt} draggable={false} />;
}
