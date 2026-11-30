import { CheckCircle } from "@phosphor-icons/react/dist/csr/CheckCircle";
import { App as AntApp } from "antd";
import { useCallback, useEffect, useRef } from "react";
import type { RecordView, Venue } from "./api/contracts";
import { t } from "./i18n";

const BUY_FILL_SOUND_URL = "/audio/buy-fill-notification.mp3";
const MAX_SEEN_FILL_IDS = 500;

const VENUE_LABELS: Record<Venue, string> = {
  binance: "Binance",
  okx: "OKX",
  bybit: "Bybit",
  bitget: "Bitget",
  gate: "Gate",
  gate_cross_ex: "Gate CrossEx",
  hyperliquid: "Hyperliquid",
  aster: "Aster",
  kraken: "Kraken",
};

export type BrowserNotificationPermissionState = NotificationPermission | "unsupported" | "insecure";

interface BuyFillNotice {
  venue: string;
  account: string;
  instrument: string;
  quantity: string;
  price: string;
}

export function browserNotificationPermission(): BrowserNotificationPermissionState {
  if (!("Notification" in window)) return "unsupported";
  if (!window.isSecureContext) return "insecure";
  return Notification.permission;
}

export async function requestBrowserNotificationPermission(): Promise<BrowserNotificationPermissionState> {
  const current = browserNotificationPermission();
  if (current !== "default") return current;
  return Notification.requestPermission();
}

function parseBuyFill(record: RecordView): BuyFillNotice | null {
  if (record.kind !== "fill") return null;
  const [venue, account, instrument, ...detailParts] = record.summary
    .split(" · ")
    .map((part) => part.trim());
  const detail = detailParts.join(" · ");
  const match = /^买入\s+(\S+)\s+@\s+(.+)$/.exec(detail);
  if (!venue || !account || !instrument || !match) return null;
  return {
    venue: VENUE_LABELS[venue as Venue] ?? venue,
    account,
    instrument,
    quantity: match[1],
    price: match[2],
  };
}

const activeAudio = new Set<HTMLAudioElement>();

function playBuyFillSound(): void {
  const audio = new Audio(BUY_FILL_SOUND_URL);
  audio.preload = "auto";
  audio.volume = 0.8;
  activeAudio.add(audio);
  const release = () => activeAudio.delete(audio);
  audio.addEventListener("ended", release, { once: true });
  audio.addEventListener("error", release, { once: true });
  void audio.play().catch(release);
}

function primeBuyFillSound(): void {
  const audio = new Audio(BUY_FILL_SOUND_URL);
  audio.preload = "auto";
  audio.muted = true;
  void audio.play()
    .then(() => {
      audio.pause();
      audio.currentTime = 0;
    })
    .catch(() => undefined);
}

async function showSystemBuyFillNotice(recordId: string, fill: BuyFillNotice): Promise<void> {
  if (browserNotificationPermission() !== "granted") return;
  const title = t("买入成功：{0}", [fill.instrument]);
  const options: NotificationOptions = {
    body: t("{0} / {1}，数量 {2}，价格 {3}", [fill.venue, fill.account, fill.quantity, fill.price]),
    icon: "/icon.svg",
    badge: "/icon.svg",
    tag: `buy-fill-${recordId}`,
    silent: true,
  };

  try {
    const registration = "serviceWorker" in navigator
      ? await navigator.serviceWorker.getRegistration()
      : undefined;
    if (registration) {
      await registration.showNotification(title, options);
      return;
    }
    new Notification(title, options);
  } catch {
    // The in-app notice remains available when a browser rejects system notifications.
  }
}

export function useBuyFillNotifications(): (record: RecordView) => void {
  const { notification } = AntApp.useApp();
  const seenFillIds = useRef(new Set<string>());
  const seenFillOrder = useRef<string[]>([]);

  useEffect(() => {
    const prime = () => primeBuyFillSound();
    window.addEventListener("pointerdown", prime, { capture: true, once: true });
    window.addEventListener("keydown", prime, { capture: true, once: true });
    return () => {
      window.removeEventListener("pointerdown", prime, true);
      window.removeEventListener("keydown", prime, true);
    };
  }, []);

  return useCallback((record: RecordView) => {
    const fill = parseBuyFill(record);
    if (!fill || seenFillIds.current.has(record.id)) return;

    seenFillIds.current.add(record.id);
    seenFillOrder.current.push(record.id);
    if (seenFillOrder.current.length > MAX_SEEN_FILL_IDS) {
      const expiredId = seenFillOrder.current.shift();
      if (expiredId) seenFillIds.current.delete(expiredId);
    }

    playBuyFillSound();
    notification.success({
      key: `buy-fill-${record.id}`,
      className: "buy-fill-notification",
      message: t("买入成功"),
      description: t("{0} / {1} / {2}，数量 {3}，价格 {4}", [fill.venue, fill.account, fill.instrument, fill.quantity, fill.price]),
      placement: "bottomRight",
      duration: 6,
      icon: <CheckCircle size={19} weight="fill" aria-hidden="true" />,
    });

    if (document.visibilityState !== "visible") {
      void showSystemBuyFillNotice(record.id, fill);
    }
  }, [notification]);
}
