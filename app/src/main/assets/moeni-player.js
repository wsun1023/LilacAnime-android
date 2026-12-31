// Render only the site's media and subtitle layers. The foreground Lilac
// WebView owns the controls. No Android JS interface is exposed to the site.
(hash, initial) => {
  if (location.origin !== 'https://moeni.net' || window.lilacMedia) return;
  const css = document.createElement('style');
  css.textContent = `
    html, body { overflow:hidden!important; background:black!important }
    body * { visibility:hidden!important }
    #player, #player * { visibility:visible!important }
    #player { position:fixed!important; inset:0!important; width:100vw!important;
      height:100vh!important; max-height:none!important; z-index:2147483646!important }
    #player :is(.art-bottom,.art-mask,.art-top,.art-state,.art-settings,.art-contextmenu,.player-top) { display:none!important }
    #player video { object-fit:contain!important }
  `;
  document.head.append(css);
  let selected = false, started = false;
  const prefs = { ...initial, paused:false };
  const choose = setInterval(() => {
    const link = Array.from(document.querySelectorAll('.list-group-item a[href^="#"]'))
      .find(a => a.hash === hash);
    if (!link) return;
    clearInterval(choose);
    // Wait for the site's initial three-second play countdown.
    setTimeout(() => {
      selected = true;
      link.click();
    }, 3600);
  }, 250);

  window.lilacMedia = (cmd = {}) => {
    const v = selected && document.querySelector('#player video');
    if (cmd.type === 'play' || cmd.type === 'pause') prefs.paused = cmd.type === 'pause';
    if (cmd.type === 'rate') prefs.rate = cmd.rate;
    if (cmd.type === 'volume') Object.assign(prefs, {volume:cmd.volume, muted:cmd.muted});
    if (cmd.type === 'seek') prefs.startSec = cmd.sec;
    if (!v || !Number.isFinite(v.duration) || v.duration <= 0 || !v.videoWidth) return null;
    if (!started || cmd.type === 'rate') v.playbackRate = prefs.rate;
    if (!started || cmd.type === 'volume') {
      v.volume = prefs.volume;
      v.muted = prefs.muted;
    }
    if (prefs.startSec != null && (started || prefs.startSec > 0)) {
      v.currentTime = Math.min(prefs.startSec, v.duration);
    }
    prefs.startSec = null;
    if (!started || cmd.type === 'play' || cmd.type === 'pause') {
      if (prefs.paused) v.pause();
      else v.play().catch(() => {});
    }
    started = true;
    return {
      duration:v.duration, currentTime:v.currentTime, rate:v.playbackRate,
      videoWidth:v.videoWidth, videoHeight:v.videoHeight,
      bufferedEnd:v.buffered.length ? v.buffered.end(v.buffered.length-1) : 0,
      status:v.error ? 'error' : v.ended ? 'ended' : v.paused ? 'paused' :
        v.readyState < 3 ? 'buffering' : 'playing'
    };
  };
}
