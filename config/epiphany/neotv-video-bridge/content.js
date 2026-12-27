(() => {
  "use strict";

  const HANDOFF_COOLDOWN_MS = 5000;
  let lastUrl = "";
  let lastTime = 0;

  function pickTargetUrl(video) {
    const src = video.currentSrc || video.src || "";
    if (src && /^https?:\/\//i.test(src) && !src.startsWith("blob:")) {
      return src;
    }
    const pageUrl = window.location.href || "";
    return /^https?:\/\//i.test(pageUrl) ? pageUrl : "";
  }

  function shouldSkip(video) {
    // Widevine/DRM streams cannot be played in external mpv/yt-dlp.
    if (video.mediaKeys) {
      return true;
    }
    // Skip short or looping muted background videos / animated UI clips.
    if (video.muted && (video.loop || (video.duration > 0 && video.duration < 25))) {
      return true;
    }
    return false;
  }

  function triggerHandoff(targetUrl) {
    const now = Date.now();
    if (!targetUrl || (targetUrl === lastUrl && now - lastTime < HANDOFF_COOLDOWN_MS)) {
      return;
    }
    lastUrl = targetUrl;
    lastTime = now;

    const a = document.createElement("a");
    a.href = "neotv-video://play?url=" + encodeURIComponent(targetUrl);
    a.style.display = "none";
    (document.body || document.documentElement).appendChild(a);
    a.click();
    a.remove();
  }

  document.addEventListener(
    "play",
    (event) => {
      const video = event.target;
      if (!(video instanceof HTMLVideoElement) || shouldSkip(video)) {
        return;
      }
      const targetUrl = pickTargetUrl(video);
      if (!targetUrl) {
        return;
      }
      video.pause();
      triggerHandoff(targetUrl);
    },
    true
  );
})();
