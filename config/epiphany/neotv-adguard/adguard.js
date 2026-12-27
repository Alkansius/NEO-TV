(() => {
  "use strict";

  // 1. Inject AdGuard-style cosmetic hiding rules for common banners, overlays, and ad slots.
  const COSMETIC_CSS = `
    ins.adsbygoogle,
    .adsbygoogle,
    .ad-banner,
    .ad-container,
    .ad-slot,
    .ad-wrapper,
    .ad-overlay,
    .adsbox,
    .advert,
    .advertisement,
    .banner-ad,
    .sponsored-content,
    .sticky-ad,
    [id^="google_ads_iframe"],
    [id^="div-gpt-ad"],
    [data-ad-slot],
    [data-google-query-id],
    iframe[src*="doubleclick.net"],
    iframe[src*="googlesyndication.com"],
    iframe[src*="adservice.google"],
    iframe[src*="taboola.com"],
    iframe[src*="outbrain.com"],
    iframe[src*="popads.net"],
    iframe[src*="exoclick.com"],
    iframe[src*="propellerads.com"] {
      display: none !important;
      visibility: hidden !important;
      height: 0 !important;
      min-height: 0 !important;
      max-height: 0 !important;
      pointer-events: none !important;
    }
  `;

  function injectStyle() {
    if (document.getElementById("neotv-adguard-style")) {
      return;
    }
    const style = document.createElement("style");
    style.id = "neotv-adguard-style";
    style.textContent = COSMETIC_CSS;
    (document.head || document.documentElement).appendChild(style);
  }

  injectStyle();
  document.addEventListener("DOMContentLoaded", injectStyle, { once: true });

  // 2. Block unsolicited popup / popunder windows from third-party ad scripts.
  const origOpen = window.open;
  let lastGestureTs = 0;
  document.addEventListener(
    "click",
    () => {
      lastGestureTs = Date.now();
    },
    true
  );

  const AD_POP_RE =
    /(doubleclick|googlesyndication|popads|popcash|propellerads|exoclick|adsterra|juicyads|trafficjunky|clickadu|hilltopads|onclickads)/i;

  window.open = function (url, target, features) {
    const raw = String(url || "");
    if (AD_POP_RE.test(raw)) {
      return null;
    }
    const recentClick = Date.now() - lastGestureTs < 1200;
    if (!recentClick) {
      return null;
    }
    return origOpen.call(window, url, target, features);
  };
})();
