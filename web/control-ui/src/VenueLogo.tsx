import type { Venue } from "./api/contracts";

export const VENUE_LABELS: Record<Venue, string> = {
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

export function VenueLogo({ venue }: { venue: Venue }) {
  if (venue === "binance") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 24 24" aria-hidden="true">
        <path d="M16.624 13.92 19.342 16.636 11.989 23.989 4.636 16.637 7.353 13.92l4.636 4.66 4.635-4.66Zm4.637-4.636L24 12l-2.715 2.716L18.568 12l2.693-2.716Zm-9.272 0 2.716 2.692-2.716 2.717L9.272 12l2.717-2.716Zm-9.273 0L5.409 12l-2.692 2.692L0 12l2.716-2.716ZM11.989.012l7.353 7.329-2.718 2.715-4.635-4.636-4.636 4.66-2.717-2.716L11.989.012Z" />
      </svg>
    );
  }

  if (venue === "okx") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 24 24" aria-hidden="true">
        <path d="M2 6h6v5H2V6Zm0 7h6v5H2v-5Zm8-7h5v5h-5V6Zm0 7h5v5h-5v-5Zm7-7h5v5h-5V6Zm0 7h5v5h-5v-5Z" />
      </svg>
    );
  }

  if (venue === "bybit") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 24 24" aria-hidden="true">
        <path d="M4 4h7.2c3 0 4.8 1.5 4.8 4 0 1.6-.8 2.8-2.1 3.4 1.8.5 2.9 1.9 2.9 3.9 0 3-2.1 4.7-5.5 4.7H4V4Zm3.1 2.8v3.3h3.7c1.3 0 2-.6 2-1.7s-.7-1.6-2-1.6H7.1Zm0 6v4.4h4c1.6 0 2.5-.8 2.5-2.2 0-1.5-.9-2.2-2.5-2.2h-4Z" />
        <path className="venue-logo__accent" d="m18.3 4 1.7 1.7-2.8 2.8-1.7-1.7L18.3 4Z" />
      </svg>
    );
  }

  if (venue === "bitget") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 48 48" aria-hidden="true">
        <path d="M19.643 5.5 7.667 17.47a1.84 1.84 0 0 0 0 2.6l9.206 9.2h8.94L15.743 19.203a.61.61 0 0 1 0-.866L28.586 5.5h-8.943Zm8.714 37 11.976-11.97a1.84 1.84 0 0 0 0-2.6l-9.206-9.2h-8.94l10.07 10.067a.61.61 0 0 1 0 .866L19.414 42.5h8.943Z" />
      </svg>
    );
  }

  if (venue === "gate" || venue === "gate_cross_ex") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="145 47 159 159" aria-hidden="true">
        <path d="M224.114 167.436c-22.822 0-41.322-18.5-41.322-41.322s18.5-41.322 41.322-41.322V51C182.606 51 149 84.606 149 126.114s33.653 75.114 75.114 75.114 75.114-33.652 75.114-75.114h-33.792c0 22.822-18.5 41.322-41.322 41.322Z" />
        <path className="venue-logo__accent" d="M265.436 84.792h-41.322v41.322h41.322V84.792Z" />
      </svg>
    );
  }

  if (venue === "hyperliquid") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 24 24" aria-hidden="true">
        <path d="M2.2 12c0-4.2 1.6-7.3 3.8-7.3 1.7 0 2.5 1.8 3.5 4.3 1.1 2.6 1.7 3.9 2.7 3.9 1.3 0 2-2.1 2.8-4.5.8-2.5 1.7-4.7 3.7-4.7 2.2 0 3.1 3.5 3.1 7.5 0 4.5-1.1 8.1-3.4 8.1-1.8 0-2.6-1.9-3.6-4.3-1-2.6-1.6-3.9-2.7-3.9-1.3 0-2 2.1-2.8 4.5-.8 2.5-1.7 4.7-3.8 4.7-2.3 0-3.3-3.7-3.3-8.3Z" />
      </svg>
    );
  }

  if (venue === "aster") {
    return (
      <svg className="venue-logo" data-venue={venue} viewBox="0 0 24 24" aria-hidden="true">
        <path d="M12 1.8 15 8l6.8.9-5 4.8 1.3 6.7-6.1-3.2-6.1 3.2 1.3-6.7-5-4.8L9 8l3-6.2Zm0 5.1-1.2 2.6-2.9.4 2.1 2-.5 2.9 2.5-1.4 2.5 1.4-.5-2.9 2.1-2-2.9-.4L12 6.9Z" />
      </svg>
    );
  }

  return (
    <svg className="venue-logo" data-venue={venue} viewBox="0 0 42 32" aria-hidden="true">
      <path d="M20.996 0C9.397 0 0 9.12 0 20.366v8.727C0 30.7 1.343 32 2.996 32S6 30.7 6 29.093v-8.727c0-1.608 1.337-2.911 2.998-2.911 1.655 0 2.998 1.303 2.998 2.911v8.727C11.996 30.7 13.34 32 14.995 32c1.659 0 3.002-1.3 3.002-2.907v-8.727c0-1.608 1.344-2.911 2.998-2.911 1.662 0 3.006 1.303 3.006 2.911v8.727c0 1.607 1.343 2.907 2.996 2.907s2.998-1.3 2.998-2.907v-8.727c0-1.608 1.343-2.911 3.005-2.911 1.655 0 2.998 1.303 2.998 2.911v8.727C36 30.7 37.343 32 39.002 32 40.657 32 42 30.7 42 29.093v-8.727C42 9.12 32.596 0 20.996 0Z" />
    </svg>
  );
}
