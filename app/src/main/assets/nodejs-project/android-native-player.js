// Native opt-in ExoPlayer + GLES 3.2 video player adapter (Android only, Phase 0~1 passthrough).
// Off (default): WebView <video> + hls.js / Anime4K / Snapdragon WebGL2 / video-cleanup run unchanged.
// On: MainActivity puts a native SurfaceView behind mainWebView; when playback starts, ExoPlayer decodes
// zero-copy into GL_TEXTURE_EXTERNAL_OES and mainWebView turns transparent so controls, gestures, settings
// and subtitles stay in HTML/JS. Any error falls back cleanly to WebView <video>.
(() => {
  'use strict';

  const channel = window.__lilacNativePlayer;
  if (!channel || typeof channel.postMessage !== 'function') return;

  const PREF_KEY = 'playerNativeInterp';
  const FPS_KEY = 'playerNativeMaxFps';
  const UPSCALE_KEY = 'playerNativeUpscale';
  const MASK_KEY = 'playerNativeMaskLevel';
  const VK_KEY = 'playerNativeVulkan';
  const AI_MODE_KEY = 'playerNativeAiMode';
  const AI_RES_KEY = 'playerNativeAiRes';
  const AI_GSR_KEY = 'playerNativeAiGsr';

  const video = document.getElementById('video');
  if (!video) return;

  const state = {
    probe: null,
    moeni: false,
    active: false,
    overlayOn: false,
    src: '',
    currentTime: 0,
    duration: 0,
    bufferedEnd: 0,
    paused: true,
    ended: false,
    readyState: 0,
    videoWidth: 0,
    videoHeight: 0,
    playbackRate: 1,
    volume: 1,
    muted: false,
    levels: [],
    manualLevel: -1,
    statsText: '',
    statusText: '',
    fallbackFn: null,
    seekUntil: 0,
    lastTimeSyncMs: 0,
    loadedMetadataSent: false,
    defaultQualityApplied: false,
    aiModelStatus: 'missing', // 'missing' | 'downloading' | 'ready' | 'error'
    aiModelProgress: 0,
    aiModelMessage: '',
    aiBackend: 'off',
  };

  // --- Phase 4: Native-mode Subtitle Synchronization (ASS via JASSUB + VTT/SRT/SMI DOM overlay) ---
  const subState = {
    rafId: 0,
    overlay: null,
    topEl: null,
    bottomEl: null,
    lastAssTime: -1,
    lastVttKey: '',
    forceRedraw: false,
  };

  function smoothMediaTime() {
    if (state.paused || state.ended || state.readyState < 3) return state.currentTime;
    const dt = Math.max(0, Math.min(0.25, (performance.now() - state.lastTimeSyncMs) / 1000));
    return state.currentTime + dt * state.playbackRate;
  }

  function ensureVttOverlay() {
    if (subState.overlay) return subState.overlay;
    const stage = document.getElementById('videoStage');
    if (!stage) return null;
    const overlay = document.createElement('div');
    overlay.id = 'nativeVttOverlay';
    overlay.className = 'native-vtt-overlay hidden';
    overlay.setAttribute('aria-hidden', 'true');
    const topEl = document.createElement('div');
    topEl.className = 'native-vtt-top';
    const bottomEl = document.createElement('div');
    bottomEl.className = 'native-vtt-bottom';
    overlay.append(topEl, bottomEl);
    video.insertAdjacentElement('afterend', overlay);
    subState.overlay = overlay;
    subState.topEl = topEl;
    subState.bottomEl = bottomEl;
    return overlay;
  }

  function pictureBox() {
    const sw = video.clientWidth || 0;
    const sh = video.clientHeight || 0;
    if (!sw || !sh) return { x: 0, y: 0, w: 0, h: 0 };
    if (video.style.objectFit === 'fill' || !state.videoWidth || !state.videoHeight) {
      return { x: video.offsetLeft || 0, y: video.offsetTop || 0, w: sw, h: sh };
    }
    const vr = state.videoWidth / state.videoHeight;
    let w, h;
    if (sw / sh > vr) {
      h = sh;
      w = sh * vr;
    } else {
      w = sw;
      h = sw / vr;
    }
    return {
      x: (video.offsetLeft || 0) + (sw - w) / 2,
      y: (video.offsetTop || 0) + (sh - h) / 2,
      w,
      h,
    };
  }

  function styleVttOverlay() {
    const overlay = ensureVttOverlay();
    if (!overlay) return;
    const box = pictureBox();
    const boxH = box.h || 720;
    if (box.w > 0 && box.h > 0) {
      overlay.style.left = `${box.x}px`;
      overlay.style.top = `${box.y}px`;
      overlay.style.width = `${box.w}px`;
      overlay.style.height = `${box.h}px`;
    }
    const size = Number(localStorage.getItem('subtitleSize') || 100);
    const bold = localStorage.getItem('vttBold') !== 'false';
    const keepStyle = localStorage.getItem('vttStyle') !== 'false';
    const rawLh = Number(localStorage.getItem('subtitleLineHeight') || 0);
    const lh = rawLh >= 50 && rawLh <= 300 ? rawLh / 100 : 1.35;
    const outline = Math.max(0, Number(localStorage.getItem('vttOutline') ?? 2)) * boxH / 720;
    const fontSize = boxH * 0.05 * 1.1 * size / 100;
    const ring = outline
      ? [...Array(16)].map((_, i) => {
          const a = i * Math.PI / 8;
          return `${(Math.cos(a) * outline).toFixed(2)}px ${(Math.sin(a) * outline).toFixed(2)}px 0 #000`;
        }).join(',')
      : 'none';
    const hasLilacFont = [...document.fonts].some(f => f.family === 'LilacSubtitle' && f.status === 'loaded');
    overlay.style.fontFamily = hasLilacFont ? "LilacSubtitle,'Malgun Gothic',sans-serif" : "'Malgun Gothic',sans-serif";
    overlay.style.fontSize = `${fontSize}px`;
    overlay.style.fontWeight = bold ? '700' : '400';
    overlay.style.lineHeight = String(lh);
    overlay.style.textShadow = ring;
    overlay.classList.toggle('vtt-strip-style', !keepStyle);

    const position = Number(localStorage.getItem('subtitlePosition') || 15);
    const baseline = Math.min(97, Math.max(55, Math.round(100 - position))) - 22 / 720 * 100;
    subState.bottomEl.style.bottom = `${Math.max(0, 100 - baseline)}%`;
  }

  function hideVttOverlay() {
    if (subState.overlay && !subState.overlay.classList.contains('hidden')) {
      subState.overlay.classList.add('hidden');
    }
    if (subState.lastVttKey) {
      subState.lastVttKey = '';
      if (subState.topEl) subState.topEl.textContent = '';
      if (subState.bottomEl) subState.bottomEl.textContent = '';
    }
  }

  function renderCueContainer(el, cues, keepStyle) {
    el.textContent = '';
    for (const cue of cues) {
      const span = document.createElement('span');
      span.className = 'native-vtt-line';
      if (keepStyle && typeof cue.getCueAsHTML === 'function') {
        span.append(cue.getCueAsHTML());
      } else {
        span.textContent = cue.text;
      }
      el.append(span);
    }
  }

  function renderVttAt(t) {
    const enabledBox = document.getElementById('subtitleEnabled');
    const show = (!enabledBox || enabledBox.checked) && !window.LilacAss?.active;
    const track = video.textTracks?.[0];
    if (!show || !track || track.mode === 'disabled' || !track.cues?.length) {
      hideVttOverlay();
      return;
    }
    const topCues = [];
    const bottomCues = [];
    for (let i = 0; i < track.cues.length; i++) {
      const cue = track.cues[i];
      if (cue.startTime <= t && cue.endTime > t) {
        if (cue.lilacTop) topCues.push(cue);
        else bottomCues.push(cue);
      }
    }
    if (!topCues.length && !bottomCues.length) {
      hideVttOverlay();
      return;
    }
    const keepStyle = localStorage.getItem('vttStyle') !== 'false';
    const key = `${keepStyle ? 1 : 0}|${topCues.map(c => c.text).join('\n')}|${bottomCues.map(c => c.text).join('\n')}`;
    const overlay = ensureVttOverlay();
    if (!overlay) return;
    if (overlay.classList.contains('hidden')) {
      styleVttOverlay();
      overlay.classList.remove('hidden');
    }
    if (key !== subState.lastVttKey || subState.forceRedraw) {
      subState.lastVttKey = key;
      renderCueContainer(subState.topEl, topCues, keepStyle);
      renderCueContainer(subState.bottomEl, bottomCues, keepStyle);
    }
  }

  function tickSubtitles() {
    subState.rafId = 0;
    if (!isActive()) {
      hideVttOverlay();
      return;
    }
    const t = smoothMediaTime();
    const force = subState.forceRedraw;
    subState.forceRedraw = false;

    if (window.LilacAss?.active) {
      hideVttOverlay();
      if (state.videoWidth > 0 && state.videoHeight > 0) {
        if (force || Math.abs(t - subState.lastAssTime) >= 0.012) {
          subState.lastAssTime = t;
          window.LilacAss.renderAt?.(t, state.videoWidth, state.videoHeight, force);
        }
      }
    } else {
      subState.lastAssTime = -1;
      renderVttAt(t);
    }
    subState.rafId = requestAnimationFrame(tickSubtitles);
  }

  function startSubtitleLoop() {
    if (subState.rafId) return;
    subState.forceRedraw = true;
    subState.rafId = requestAnimationFrame(tickSubtitles);
  }

  function stopSubtitleLoop() {
    if (subState.rafId) {
      cancelAnimationFrame(subState.rafId);
      subState.rafId = 0;
    }
    subState.lastAssTime = -1;
    hideVttOverlay();
  }

  function refreshSubtitles() {
    if (!isActive()) {
      hideVttOverlay();
      return;
    }
    styleVttOverlay();
    subState.forceRedraw = true;
    if (!subState.rafId) startSubtitleLoop();
  }

  const enabled = () => localStorage.getItem(PREF_KEY) === 'true';
  const maxFpsPref = () => {
    const v = Number(localStorage.getItem(FPS_KEY) || 60);
    return [0, 60, 90, 120].includes(v) ? v : 60;
  };
  const upscalePref = () => {
    const v = localStorage.getItem(UPSCALE_KEY) || 'off';
    return ['off', 'gsr', 'gsr-sharp'].includes(v) ? v : 'off';
  };
  const maskPref = () => {
    const raw = localStorage.getItem(MASK_KEY);
    if (raw == null) return 2;
    const v = Number(raw);
    return [0, 1, 2, 3].includes(v) ? v : 2;
  };
  const vulkanPref = () => localStorage.getItem(VK_KEY) !== 'false';
  const aiModePref = () => {
    const v = Number(localStorage.getItem(AI_MODE_KEY) || 0);
    return v > 0 ? 1 : 0;
  };
  const aiResPref = () => {
    const v = localStorage.getItem(AI_RES_KEY);
    return v === '360p' ? '360p' : '320p';
  };
  const aiGsrPref = () => localStorage.getItem(AI_GSR_KEY) !== 'false';

  const isCasting = () => typeof window.castingThis === 'function' && window.castingThis();
  const isActive = () => state.active && !isCasting();

  function send(payload) {
    try {
      channel.postMessage(JSON.stringify(payload));
    } catch (e) {
      console.warn('[native-player] postMessage failed', e);
    }
  }

  // Wrap #video's existing descriptors (which player.js's Cast shim may already have installed)
  // so app.js, player.js, and android-player-gestures.js work seamlessly without duplicating UI logic.
  function installVideoProxy() {
    const proto = HTMLMediaElement.prototype;
    const videoProto = HTMLVideoElement.prototype;
    const desc = (prop, fallbackProto = proto) =>
      Object.getOwnPropertyDescriptor(video, prop) || Object.getOwnPropertyDescriptor(fallbackProto, prop);

    const prevTime = desc('currentTime');
    const prevDuration = desc('duration');
    const prevPaused = desc('paused');
    const prevEnded = desc('ended');
    const prevReadyState = desc('readyState');
    const prevRate = desc('playbackRate');
    const prevVolume = desc('volume');
    const prevMuted = desc('muted');
    const prevVideoWidth = desc('videoWidth', videoProto);
    const prevVideoHeight = desc('videoHeight', videoProto);
    const prevPlay = video.play.bind(video);
    const prevPause = video.pause.bind(video);

    Object.defineProperty(video, 'currentTime', {
      configurable: true,
      get() {
        return isActive() ? state.currentTime : prevTime.get.call(video);
      },
      set(val) {
        if (isActive()) {
          const sec = Math.max(0, Number(val) || 0);
          state.currentTime = sec;
          state.lastTimeSyncMs = performance.now();
          state.seekUntil = Date.now() + 800;
          subState.forceRedraw = true;
          send({ type: 'seek', sec });
          setTimeout(() => { if (isActive()) video.dispatchEvent(new Event('timeupdate')); }, 0);
          return;
        }
        prevTime.set.call(video, val);
      },
    });

    Object.defineProperty(video, 'duration', {
      configurable: true,
      get() {
        return isActive() ? (state.duration > 0 ? state.duration : NaN) : prevDuration.get.call(video);
      },
    });

    Object.defineProperty(video, 'paused', {
      configurable: true,
      get() {
        return isActive() ? state.paused : prevPaused.get.call(video);
      },
    });

    Object.defineProperty(video, 'ended', {
      configurable: true,
      get() {
        return isActive() ? state.ended : prevEnded.get.call(video);
      },
    });

    Object.defineProperty(video, 'readyState', {
      configurable: true,
      get() {
        return isActive() ? state.readyState : prevReadyState.get.call(video);
      },
    });

    Object.defineProperty(video, 'videoWidth', {
      configurable: true,
      get() {
        return isActive() ? state.videoWidth : prevVideoWidth.get.call(video);
      },
    });

    Object.defineProperty(video, 'videoHeight', {
      configurable: true,
      get() {
        return isActive() ? state.videoHeight : prevVideoHeight.get.call(video);
      },
    });

    Object.defineProperty(video, 'playbackRate', {
      configurable: true,
      get() {
        return isActive() ? state.playbackRate : prevRate.get.call(video);
      },
      set(val) {
        const rate = Math.max(0.25, Math.min(4, Number(val) || 1));
        if (isActive()) {
          state.playbackRate = rate;
          send({ type: 'rate', rate });
          video.dispatchEvent(new Event('ratechange'));
          return;
        }
        prevRate.set.call(video, rate);
      },
    });

    Object.defineProperty(video, 'volume', {
      configurable: true,
      get() {
        return isActive() ? state.volume : prevVolume.get.call(video);
      },
      set(val) {
        const vol = Math.max(0, Math.min(1, Number(val)));
        if (isActive()) {
          state.volume = Number.isFinite(vol) ? vol : 1;
          send({ type: 'volume', volume: state.volume, muted: state.muted });
          video.dispatchEvent(new Event('volumechange'));
          return;
        }
        prevVolume.set.call(video, val);
      },
    });

    Object.defineProperty(video, 'muted', {
      configurable: true,
      get() {
        return isActive() ? state.muted : prevMuted.get.call(video);
      },
      set(val) {
        const m = Boolean(val);
        if (isActive()) {
          state.muted = m;
          send({ type: 'volume', volume: state.volume, muted: state.muted });
          video.dispatchEvent(new Event('volumechange'));
          return;
        }
        prevMuted.set.call(video, m);
      },
    });

    video.play = function () {
      if (isActive()) {
        state.paused = false;
        state.ended = false;
        send({ type: 'play' });
        video.dispatchEvent(new Event('play'));
        return Promise.resolve();
      }
      return prevPlay();
    };

    video.pause = function () {
      if (isActive()) {
        state.paused = true;
        send({ type: 'pause' });
        video.dispatchEvent(new Event('pause'));
        return;
      }
      return prevPause();
    };
  }

  function setOverlayClass(on) {
    state.overlayOn = Boolean(on);
    document.body.classList.toggle('native-player-active', state.overlayOn);
  }

  function applyDefaultQualityIfNeeded() {
    if (state.defaultQualityApplied || state.levels.length < 2) return;
    state.defaultQualityApplied = true;
    const wanted = parseInt(localStorage.getItem('defaultQuality') || '1080p', 10);
    if (!wanted) return;
    const exact = state.levels.find(l => l.height === wanted);
    const below = state.levels.filter(l => l.height && l.height <= wanted).sort((a, b) => b.height - a.height)[0];
    const choice = exact || below;
    if (choice) setQuality(choice.index);
  }

  function onNativeMessage(event) {
    let msg = null;
    try {
      msg = JSON.parse(event.data);
    } catch {
      return;
    }
    if (!msg || !msg.type) return;

    if (msg.type === 'probe') {
      state.probe = msg;
      syncUI();
      return;
    }

    if (msg.type === 'aiModel') {
      const prevStatus = state.aiModelStatus;
      state.aiModelStatus = msg.status || 'missing';
      state.aiModelProgress = Number(msg.progress) || 0;
      state.aiModelMessage = msg.message || '';
      if (msg.backend) state.aiBackend = msg.backend;
      if (prevStatus !== 'ready' && state.aiModelStatus === 'ready' && msg.backend !== 'error' && aiModePref() > 0 && state.active) {
        sendAiOptions();
      }
      syncUI();
      return;
    }

    if (!state.active) return;

    switch (msg.type) {
      case 'firstFrame': {
        setOverlayClass(true);
        const empty = document.getElementById('playerEmpty');
        if (empty) empty.classList.add('hidden');
        break;
      }
      case 'ready': {
        const hadMeta = state.loadedMetadataSent;
        if (msg.duration > 0) state.duration = msg.duration;
        if (msg.videoWidth > 0) state.videoWidth = msg.videoWidth;
        if (msg.videoHeight > 0) state.videoHeight = msg.videoHeight;
        if (Array.isArray(msg.levels)) state.levels = msg.levels;
        if (typeof msg.manualLevel === 'number') state.manualLevel = msg.manualLevel;
        if (state.readyState < 3) state.readyState = 3;

        if (!hadMeta && (state.duration > 0 || state.videoWidth > 0)) {
          state.loadedMetadataSent = true;
          video.dispatchEvent(new Event('loadedmetadata'));
          video.dispatchEvent(new Event('durationchange'));
          video.dispatchEvent(new Event('canplay'));
        } else if (msg.duration > 0) {
          video.dispatchEvent(new Event('durationchange'));
        }
        applyDefaultQualityIfNeeded();
        if (typeof window.renderQualityChoices === 'function') window.renderQualityChoices();
        window.LilacAss?.resize?.();
        refreshSubtitles();
        syncUI();
        break;
      }
      case 'time': {
        if (Date.now() > state.seekUntil && Number.isFinite(msg.currentTime)) {
          state.currentTime = msg.currentTime;
          state.lastTimeSyncMs = performance.now();
        }
        if (msg.duration > 0) state.duration = msg.duration;
        if (Number.isFinite(msg.bufferedEnd)) state.bufferedEnd = msg.bufferedEnd;
        if (typeof msg.rate === 'number' && msg.rate > 0) state.playbackRate = msg.rate;
        video.dispatchEvent(new Event('timeupdate'));
        break;
      }
      case 'state': {
        const s = msg.status;
        const dl = document.getElementById('downloadStatus');
        if (s === 'buffering') {
          state.readyState = 2;
          video.dispatchEvent(new Event('waiting'));
          if (dl) dl.textContent = '버퍼링 중...';
        } else if (s === 'playing') {
          state.readyState = 4;
          state.paused = false;
          state.ended = false;
          state.lastTimeSyncMs = performance.now();
          setOverlayClass(true);
          startSubtitleLoop();
          video.dispatchEvent(new Event('canplay'));
          video.dispatchEvent(new Event('playing'));
          if (dl) dl.textContent = state.moeni ? '모에니 · WebView 재생 중' : '네이티브 ExoPlayer · GLES 재생 중';
        } else if (s === 'paused') {
          state.readyState = 4;
          state.paused = true;
          subState.forceRedraw = true;
          video.dispatchEvent(new Event('canplay'));
          video.dispatchEvent(new Event('pause'));
        } else if (s === 'ended') {
          state.paused = true;
          state.ended = true;
          subState.forceRedraw = true;
          video.dispatchEvent(new Event('ended'));
        }
        syncUI();
        break;
      }
      case 'stats': {
        const gles = msg.gles || '3.0';
        const backendTag = msg.vulkan ? 'Vulkan 비동기 Compute' : msg.compute ? `GLES ${gles} Compute` : `GLES ${gles}`;
        const dim = state.videoWidth && state.videoHeight ? `${state.videoWidth}×${state.videoHeight}` : '';
        const target = msg.targetFps > 0 ? `목표 ${msg.targetFps}` : '원본';
        const upTag = msg.upscale === 2 ? ' · GSR+' : msg.upscale === 1 ? ' · GSR' : '';
        const timing = msg.targetFps > 0
          ? (msg.vulkan
            ? `Vk ME ${msg.meMs ?? 0}ms / GL 렌더 ${msg.drawMs ?? 0}ms`
            : `ME ${msg.meMs ?? 0}ms / 렌더 ${msg.drawMs ?? 0}ms`)
          : `렌더 ${msg.drawMs ?? 0}ms`;
        const aiTag = (msg.aiMode > 0 && msg.aiBackend && msg.aiBackend !== 'off')
          ? (msg.aiBackend === 'loading'
            ? ' · AI 초기화 중'
            : msg.aiBackend === 'error'
              ? ' · AI 오류(기본 보간)'
              : ` · AI ${String(msg.aiBackend).toUpperCase()} ${msg.aiMs ?? 0}ms`)
          : '';
        state.statsText = `ExoPlayer · ${backendTag}${upTag} · ${dim ? `${dim} → ` : ''}${msg.renderFps || 0}fps (${target}) · ${timing}${aiTag}`;
        syncUI();
        break;
      }
      case 'aiAutoDisabled': {
        localStorage.setItem(AI_MODE_KEY, '0');
        syncUI();
        if (typeof window.toast === 'function') {
          const ms = msg.aiMs ? ` (평균 ${Math.round(msg.aiMs)}ms)` : '';
          window.toast(`기기 성능상 AI 보간이 느려${ms} 기본 프레임 보간으로 자동 전환했어요.`);
        }
        break;
      }
      case 'error': {
        const resumeAt = state.currentTime;
        const fallback = state.fallbackFn;
        stop();
        const reason = msg.message ? ` (${msg.message})` : '';
        if (typeof window.toast === 'function') {
          window.toast(state.moeni ? msg.message : `네이티브 플레이어 오류로 기본 플레이어로 전환합니다${reason}`);
        }
        if (msg.fallback && typeof fallback === 'function') {
          fallback(resumeAt);
        }
        break;
      }
    }
  }

  function shouldUse(src, context) {
    if (context?.moeniWeb) return true;
    if (!enabled() || !src) return false;
    if (context?.forceWebView) return false;
    if (state.probe && state.probe.available === false) return false;
    return true;
  }

  let uploadedMaskRef = null;
  function bytesToBase64(bytes) {
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return btoa(bin);
  }

  function setCleanup(cfg) {
    if (!state.active) return;
    send({
      type: 'cleanup',
      wmMode: cfg?.wmMode || 0,
      eraseEnabled: Boolean(cfg?.eraseEnabled),
      preview: Boolean(cfg?.preview),
      wmRects: Array.isArray(cfg?.wmRects) ? cfg.wmRects : [],
      eraseRects: Array.isArray(cfg?.eraseRects) ? cfg.eraseRects : [],
    });
  }

  function setCleanupMask(maskObj) {
    if (!state.active) return;
    if (!maskObj || !maskObj.rgba || !maskObj.width || !maskObj.height) {
      if (uploadedMaskRef !== null) {
        uploadedMaskRef = null;
        send({ type: 'cleanupMask', width: 0, height: 0 });
      }
      return;
    }
    if (uploadedMaskRef === maskObj) return;
    uploadedMaskRef = maskObj;
    const bytes = maskObj.rgba instanceof Uint8Array ? maskObj.rgba : new Uint8Array(maskObj.rgba);
    send({
      type: 'cleanupMask',
      width: maskObj.width,
      height: maskObj.height,
      originX: maskObj.origin?.[0] ?? 0,
      originY: maskObj.origin?.[1] ?? 0,
      extentX: maskObj.extent?.[0] ?? 1,
      extentY: maskObj.extent?.[1] ?? 1,
      rgbaBase64: bytesToBase64(bytes),
    });
  }

  function load(src, opts = {}) {
    stop();
    state.active = true;
    state.moeni = Boolean(opts.context?.moeniWeb);
    state.src = src;
    state.currentTime = opts.startSec > 0 ? opts.startSec : 0;
    state.duration = 0;
    state.bufferedEnd = 0;
    state.paused = false;
    state.ended = false;
    state.readyState = 1;
    state.videoWidth = 0;
    state.videoHeight = 0;
    state.playbackRate = opts.rate || 1;
    state.volume = Number.isFinite(opts.volume) ? opts.volume : 1;
    state.muted = Boolean(opts.muted);
    state.levels = [];
    state.manualLevel = -1;
    state.statsText = '';
    state.fallbackFn = typeof opts.fallback === 'function' ? opts.fallback : null;
    state.loadedMetadataSent = false;
    state.defaultQualityApplied = false;
    state.lastTimeSyncMs = performance.now();

    send({
      type: 'load', moeni: state.moeni,
      url: src,
      isHls: Boolean(opts.isHls),
      headers: opts.context?.streamHeaders || {},
      startSec: state.currentTime,
      rate: state.playbackRate,
      volume: state.volume,
      muted: state.muted,
      aspect: opts.aspect || 'original',
      autoplay: true,
    });
    if (!state.moeni) {
      sendOptions();
      sendAiOptions();
    }
    uploadedMaskRef = null;
    window.LilacAnime4K?.reset?.();
    window.LilacCleanup?.syncNative?.();
    startSubtitleLoop();
    syncUI();
  }

  function stop() {
    const wasActive = state.active;
    state.active = false;
    state.fallbackFn = null;
    state.levels = [];
    state.manualLevel = -1;
    state.statsText = '';
    stopSubtitleLoop();
    setOverlayClass(false);
    if (wasActive) {
      send({ type: 'stop' });
      syncUI();
    }
  }

  function setQuality(index) {
    state.manualLevel = index;
    send({ type: 'quality', index });
    if (typeof window.renderQualityChoices === 'function') window.renderQualityChoices();
  }

  function setAspect(aspect) {
    if (!state.active) return;
    send({ type: 'aspect', aspect: aspect || 'original' });
    refreshSubtitles();
  }

  function sendOptions() {
    send({
      type: 'options',
      maxFps: maxFpsPref(),
      upscale: upscalePref(),
      dedup: false,
      maskLevel: maskPref(),
      useVulkan: vulkanPref(),
    });
  }

  function sendAiOptions() {
    send({
      type: 'aiOptions',
      mode: maxFpsPref() > 0 ? aiModePref() : 0,
      res: aiResPref(),
      gsr: aiGsrPref(),
    });
  }

  function switchToWebViewNow() {
    const resumeAt = state.currentTime;
    const fallback = state.fallbackFn;
    localStorage.setItem(PREF_KEY, 'false');
    stop();
    syncUI();
    if (typeof fallback === 'function') {
      fallback(resumeAt);
    } else if (typeof window.toast === 'function') {
      window.toast('기본 WebView 플레이어로 전환했습니다.');
    }
  }

  function syncUI() {
    const on = enabled();
    const enableToggle = document.querySelector('#psNativePlayerEnable');
    if (enableToggle) enableToggle.checked = on;

    const aiTab = document.querySelector('#psNativeAiTab');
    if (aiTab) {
      aiTab.classList.toggle('hidden', !on);
      if (!on && aiTab.classList.contains('selected') && typeof window.showPlayerSettingsTab === 'function') {
        window.showPlayerSettingsTab('play');
      }
    }

    const section = document.querySelector('#psNativePlayerSection');
    if (section) section.classList.toggle('hidden', !on);

    const fps = maxFpsPref();
    const maxHz = state.probe?.maxRefreshRate || 120;
    document.querySelectorAll('[data-native-fps]').forEach(btn => {
      const val = Number(btn.dataset.nativeFps);
      btn.classList.toggle('hidden', val > 0 && val > maxHz);
      const selected = val === fps;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });

    const mask = maskPref();
    document.querySelectorAll('[data-native-mask-group]').forEach(g => g.classList.toggle('hidden', fps <= 0));
    document.querySelectorAll('[data-native-mask]').forEach(btn => {
      const selected = Number(btn.dataset.nativeMask) === mask;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });

    const up = upscalePref();
    document.querySelectorAll('[data-native-upscale]').forEach(btn => {
      const selected = btn.dataset.nativeUpscale === up;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });

    const vk = vulkanPref();
    document.querySelectorAll('[data-native-backend-group]').forEach(g => {
      g.classList.toggle('hidden', fps <= 0 || (state.probe && !state.probe.vulkanComputeReady));
    });
    document.querySelectorAll('[data-native-vk]').forEach(btn => {
      const selected = (btn.dataset.nativeVk === 'true') === vk;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });

    const aiMode = aiModePref();
    const aiRes = aiResPref();
    const aiGsr = aiGsrPref();
    document.querySelectorAll('[data-native-ai-group]').forEach(g => g.classList.toggle('hidden', fps <= 0));
    document.querySelectorAll('[data-native-ai-mode]').forEach(btn => {
      const selected = Number(btn.dataset.nativeAiMode) === aiMode;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });
    document.querySelectorAll('[data-native-ai-res-row]').forEach(r => r.classList.toggle('hidden', aiMode <= 0));
    document.querySelectorAll('[data-native-ai-res]').forEach(btn => {
      const selected = btn.dataset.nativeAiRes === aiRes;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });
    document.querySelectorAll('[data-native-ai-gsr-row]').forEach(r => r.classList.toggle('hidden', aiMode <= 0));
    document.querySelectorAll('[data-native-ai-gsr]').forEach(btn => {
      const selected = (btn.dataset.nativeAiGsr === 'true') === aiGsr;
      btn.classList.toggle('selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    });

    const settingsAiOpts = document.querySelector('#settingsAiPlayOptions');
    if (settingsAiOpts) settingsAiOpts.classList.toggle('hidden', !on);

    const modelMsg = state.aiModelStatus === 'downloading'
      ? (state.aiModelMessage || `AI 모델 다운로드 중 (${state.aiModelProgress}%)`)
      : state.aiModelStatus === 'ready'
        ? (state.aiModelMessage || 'RIFE 4.6 UHD (1080p 직접 워핑 · 10MB) 준비됨')
        : (state.aiModelMessage || 'RIFE 4.6 UHD (NCNN Vulkan · 약 10MB) 1회 다운로드 필요');
    document.querySelectorAll('[data-native-ai-model-status]').forEach(el => { el.textContent = modelMsg; });
    document.querySelectorAll('[data-native-ai-download]').forEach(btn => {
      if (state.aiModelStatus === 'downloading') {
        btn.textContent = `${state.aiModelProgress}%`;
        btn.disabled = true;
        btn.classList.remove('hidden');
      } else if (state.aiModelStatus === 'ready') {
        btn.classList.add('hidden');
      } else {
        btn.textContent = 'AI 모델 받기 (10MB)';
        btn.disabled = false;
        btn.classList.remove('hidden');
      }
    });
    document.querySelectorAll('[data-native-ai-delete]').forEach(btn => {
      btn.classList.toggle('hidden', state.aiModelStatus !== 'ready');
    });

    // While native player toggle is on, hide the WebGL2 Anime4K / Snapdragon sections in the sheet to avoid confusion.
    const sdSection = document.querySelector('#psSdModes')?.closest('.ps-section');
    const a4kSection = document.querySelector('#psAnime4kModes')?.closest('.ps-section');
    if (on) {
      sdSection?.classList.add('hidden');
      a4kSection?.classList.add('hidden');
    } else if (window.LilacAnime4K?.syncUI) {
      window.LilacAnime4K.syncUI();
    }

    let statusText = '다음 영상 재생 시 ExoPlayer + 네이티브 GLES로 열립니다.';
    let badgeText = '';
    let badgeReady = false;
    if (state.active && state.moeni) {
      statusText = '모에니 영상은 앱의 WebView로 재생합니다. 네이티브 영상 보정은 적용되지 않습니다.';
      badgeText = 'WebView';
    } else if (state.statsText) {
      statusText = state.statsText;
      badgeText = '실행 중';
      badgeReady = true;
    } else if (state.probe) {
      if (state.probe.available) {
        const gles = `${state.probe.glesMajor}.${state.probe.glesMinor}`;
        const comp = state.probe.vulkanComputeReady
          ? ' · Vulkan 비동기 Compute'
          : state.probe.interpComputeReady ? ' · GLES Compute 보간'
          : state.probe.computeSupported ? ' · Compute 지원' : ' · 패스스루 전용';
        statusText = `GLES ${gles}${comp} · 최대 ${state.probe.maxRefreshRate || 60}Hz`;
        badgeText = '준비됨';
        badgeReady = true;
      } else {
        statusText = '이 기기에서 네이티브 OpenGL ES를 초기화하지 못해 기본 플레이어로 동작합니다.';
        badgeText = '지원 안 됨';
        badgeReady = false;
      }
    }
    document.querySelectorAll('[data-native-status]').forEach(el => { el.textContent = statusText; });
    document.querySelectorAll('[data-native-status-badge]').forEach(badge => {
      if (badgeText) {
        badge.textContent = badgeText;
        badge.classList.toggle('ready', badgeReady);
        badge.classList.remove('hidden');
      } else {
        badge.classList.add('hidden');
      }
    });

    const fallbackBtn = document.querySelector('#psNativeFallbackBtn');
    if (fallbackBtn) fallbackBtn.classList.toggle('hidden', !state.active || state.moeni);
  }

  function wireNativeControls(root) {
    root.querySelectorAll('[data-native-fps]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(FPS_KEY, btn.dataset.nativeFps);
        sendOptions();
        sendAiOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-mask]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(MASK_KEY, btn.dataset.nativeMask);
        sendOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-upscale]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(UPSCALE_KEY, btn.dataset.nativeUpscale);
        sendOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-vk]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(VK_KEY, btn.dataset.nativeVk);
        sendOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-ai-mode]').forEach(btn => {
      btn.addEventListener('click', () => {
        const m = Number(btn.dataset.nativeAiMode);
        localStorage.setItem(AI_MODE_KEY, String(m));
        if (m > 0 && state.aiModelStatus === 'missing') {
          send({ type: 'aiDownload' });
        } else {
          sendAiOptions();
        }
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-ai-res]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(AI_RES_KEY, btn.dataset.nativeAiRes);
        sendAiOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-ai-gsr]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(AI_GSR_KEY, btn.dataset.nativeAiGsr);
        sendAiOptions();
        syncUI();
      });
    });
    root.querySelectorAll('[data-native-ai-download]').forEach(btn => {
      btn.addEventListener('click', () => send({ type: 'aiDownload' }));
    });
    root.querySelectorAll('[data-native-ai-delete]').forEach(btn => {
      btn.addEventListener('click', () => {
        localStorage.setItem(AI_MODE_KEY, '0');
        send({ type: 'aiDelete' });
        syncUI();
      });
    });
  }

  function buildUI() {
    const aiPlayBody = document.querySelector('#settingsAiPlayBody');
    if (aiPlayBody && !document.querySelector('#psNativePlayerEnable')) {
      aiPlayBody.innerHTML = `
        <label class="setting-switch">
          <span><b>네이티브 프레임 보간 플레이어 (실험적)</b><small>ExoPlayer와 네이티브 OpenGL ES / Vulkan Compute로 영상을 제로카피 디코딩·보간(60/90/120fps)하고 SGSR 업스케일과 워터마크·박힌 자막 지우기를 적용합니다. 오류 시 자동으로 기본 플레이어를 씁니다.</small></span>
          <input id="psNativePlayerEnable" type="checkbox">
        </label>
        <div class="setting-block">
          <div class="setting-title-row"><b>AI 재생 실행 환경</b><span data-native-status-badge class="status-badge hidden"></span></div>
          <p data-native-status role="status" aria-live="polite">확인하는 중…</p>
        </div>
        <div id="settingsAiPlayOptions" class="hidden">
          <div class="setting-block">
            <b>프레임 보간 목표</b>
            <div class="choice-row">
              <button type="button" data-native-fps="0">원본 (끄기)</button>
              <button type="button" data-native-fps="60">60fps</button>
              <button type="button" data-native-fps="90">90fps</button>
              <button type="button" data-native-fps="120">120fps</button>
            </div>
          </div>
          <div class="setting-block" data-native-ai-group>
            <b>AI 보간 (RIFE 4.6 UHD · 1080p 직접 워핑)</b>
            <div class="choice-row">
              <button type="button" data-native-ai-mode="0">끄기</button>
              <button type="button" data-native-ai-mode="1">켜기 (권장)</button>
            </div>
            <div data-native-ai-res-row style="margin-top:10px">
              <b>AI 모션 추론 해상도</b>
              <div class="choice-row">
                <button type="button" data-native-ai-res="320p">320p (권장)</button>
                <button type="button" data-native-ai-res="360p">360p (균형)</button>
              </div>
            </div>
            <div class="button-row" style="margin-top:10px;align-items:center">
              <button type="button" data-native-ai-download>AI 모델 받기 (10MB)</button>
              <button type="button" data-native-ai-delete class="danger-text hidden">AI 모델 삭제</button>
            </div>
            <p data-native-ai-model-status>RIFE 4.6 UHD (1080p 직접 워핑 · 약 10MB)</p>
          </div>
          <div class="setting-block">
            <b>SGSR 업스케일링</b>
            <div class="choice-row">
              <button type="button" data-native-upscale="off">끄기</button>
              <button type="button" data-native-upscale="gsr">GSR 업스케일</button>
              <button type="button" data-native-upscale="gsr-sharp">GSR · 더 선명하게</button>
            </div>
          </div>
          <div class="setting-block" data-native-mask-group>
            <b>잔상·뭉개짐 줄이기</b>
            <div class="choice-row">
              <button type="button" data-native-mask="0">끄기</button>
              <button type="button" data-native-mask="1">약하게</button>
              <button type="button" data-native-mask="2">보통</button>
              <button type="button" data-native-mask="3">강하게</button>
            </div>
            <p>강하게 할수록 화면 뭉개짐과 잔상이 줄고, 약하게 할수록 움직임이 더 부드러워집니다.</p>
          </div>
          <div class="setting-block" data-native-backend-group>
            <b>모션 추정 백엔드</b>
            <div class="choice-row">
              <button type="button" data-native-vk="true">Vulkan 비동기 (권장)</button>
              <button type="button" data-native-vk="false">GLES 3.2</button>
            </div>
            <p>Vulkan 비동기 컴퓨트 큐로 모션 추정과 프레임 보간을 병렬 실행합니다.</p>
          </div>
        </div>`;
      aiPlayBody.querySelector('#psNativePlayerEnable').addEventListener('change', e => {
        localStorage.setItem(PREF_KEY, String(Boolean(e.target.checked)));
        if (e.target.checked) {
          if (!state.probe) send({ type: 'probe' });
          send({ type: 'aiModelStatus' });
        }
        syncUI();
        if (typeof window.toast === 'function') {
          window.toast(e.target.checked
            ? '네이티브 플레이어를 켰어요. 다음 재생부터 적용됩니다.'
            : '기본 WebView 플레이어로 전환했어요.');
        }
      });
      wireNativeControls(aiPlayBody);
      document.querySelector('[data-settings-tab="aiplay"]')?.addEventListener('click', () => {
        if (!state.probe) send({ type: 'probe' });
        send({ type: 'aiModelStatus' });
        syncUI();
      });
    }

    const tabsBar = document.querySelector('#playerSettings .ps-tabs');
    const psBody = document.querySelector('#playerSettings .ps-body');
    if (tabsBar && psBody && !document.querySelector('#psNativePlayerSection')) {
      const tabBtn = document.createElement('button');
      tabBtn.type = 'button';
      tabBtn.setAttribute('role', 'tab');
      tabBtn.id = 'psNativeAiTab';
      tabBtn.dataset.psTab = 'aiplay';
      tabBtn.className = 'hidden';
      tabBtn.textContent = 'AI 재생';
      tabBtn.addEventListener('click', () => {
        if (typeof window.showPlayerSettingsTab === 'function') {
          window.showPlayerSettingsTab('aiplay');
        }
      });
      const playTab = tabsBar.querySelector('[data-ps-tab="play"]');
      if (playTab) playTab.after(tabBtn);
      else tabsBar.append(tabBtn);

      const pane = document.createElement('div');
      pane.id = 'psNativeAiPane';
      pane.className = 'ps-pane hidden';
      pane.dataset.psPane = 'aiplay';
      pane.setAttribute('role', 'tabpanel');

      const section = document.createElement('section');
      section.id = 'psNativePlayerSection';
      section.className = 'ps-section hidden';
      section.innerHTML = `<p class="ps-group">프레임 보간</p>
        <p class="ps-label">프레임 보간 목표</p>
        <div class="ps-chips">
          <button type="button" data-native-fps="0">원본 (끄기)</button>
          <button type="button" data-native-fps="60">60fps</button>
          <button type="button" data-native-fps="90">90fps</button>
          <button type="button" data-native-fps="120">120fps</button>
        </div>
        <div id="psNativeAiGroup" data-native-ai-group style="margin-top:10px">
          <p class="ps-label">AI 보간 (RIFE 4.6 UHD · 1080p 직접 워핑)</p>
          <div class="ps-chips">
            <button type="button" data-native-ai-mode="0">끄기</button>
            <button type="button" data-native-ai-mode="1">켜기 (권장)</button>
          </div>
          <div id="psNativeAiResRow" data-native-ai-res-row style="margin-top:6px">
            <p class="ps-label">AI 모션 추론 해상도</p>
            <div class="ps-chips">
              <button type="button" data-native-ai-res="320p">320p (권장)</button>
              <button type="button" data-native-ai-res="360p">360p (균형)</button>
            </div>
          </div>
          <div class="ps-row" style="margin-top:6px">
            <span><b>온디바이스 AI 모델</b><small id="psNativeAiModelStatus" data-native-ai-model-status>RIFE 4.6 UHD (1080p 직접 워핑 · 약 10MB)</small></span>
            <button id="psNativeAiDownloadBtn" data-native-ai-download type="button">AI 모델 받기 (10MB)</button>
            <button id="psNativeAiDeleteBtn" data-native-ai-delete type="button" class="hidden">삭제</button>
          </div>
          <small class="ps-note" style="margin-top:4px">AI가 모션(Flow)과 마스크만 계산하고 1080p 원본 픽셀을 직접 워핑해 해상도 저하 없이 60/90/120fps를 생성합니다.</small>
        </div>
        <p class="ps-group" style="margin-top:14px">업스케일링</p>
        <p class="ps-label">SGSR 업스케일</p>
        <div class="ps-chips">
          <button type="button" data-native-upscale="off">끄기</button>
          <button type="button" data-native-upscale="gsr">GSR 업스케일</button>
          <button type="button" data-native-upscale="gsr-sharp">GSR · 더 선명하게</button>
        </div>
        <p class="ps-group" style="margin-top:14px">화질 · 고급</p>
        <div id="psNativeMaskGroup" data-native-mask-group>
          <p class="ps-label">잔상·뭉개짐 줄이기</p>
          <div class="ps-chips">
            <button type="button" data-native-mask="0">끄기</button>
            <button type="button" data-native-mask="1">약하게</button>
            <button type="button" data-native-mask="2">보통</button>
            <button type="button" data-native-mask="3">강하게</button>
          </div>
          <small class="ps-note" style="margin-top:4px">강하게 할수록 화면 뭉개짐과 잔상이 줄고, 약하게 할수록 움직임이 더 부드러워집니다.</small>
        </div>
        <div id="psNativeBackendGroup" data-native-backend-group style="margin-top:8px">
          <p class="ps-label">모션 추정 백엔드</p>
          <div class="ps-chips">
            <button type="button" data-native-vk="true">Vulkan 비동기 (권장)</button>
            <button type="button" data-native-vk="false">GLES 3.2</button>
          </div>
          <small class="ps-note" style="margin-top:4px">Vulkan 비동기 컴퓨트 큐로 모션 추정과 프레임 보간을 병렬 실행합니다.</small>
        </div>
        <small id="psNativePlayerStatus" data-native-status class="ps-note" style="margin-top:10px" role="status" aria-live="polite"></small>
        <div class="ps-row" style="margin-top:6px">
          <span><b>기본 플레이어로 복귀</b><small>현재 회차를 WebView 플레이어로 다시 엽니다</small></span>
          <button id="psNativeFallbackBtn" type="button" class="hidden">전환</button>
        </div>`;
      pane.append(section);
      psBody.append(pane);
      wireNativeControls(section);
      section.querySelector('#psNativeFallbackBtn').addEventListener('click', switchToWebViewNow);
    }
  }

  channel.addEventListener('message', onNativeMessage);
  installVideoProxy();
  new ResizeObserver(() => { if (isActive()) refreshSubtitles(); }).observe(video);

  const init = () => {
    buildUI();
    syncUI();
    if (enabled()) {
      send({ type: 'probe' });
      send({ type: 'aiModelStatus', res: '576p' });
    }
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', init, { once: true });
  } else {
    init();
  }

  window.addEventListener('pagehide', stop);

  window.LilacNativePlayer = {
    enabled,
    active: isActive,
    shouldUse,
    load,
    stop,
    setAspect,
    setQuality,
    setCleanup,
    setCleanupMask,
    pictureBox,
    refreshSubtitles,
    qualityState: () => ({ levels: state.levels, manualLevel: state.manualLevel }),
    probe: () => send({ type: 'probe' }),
    syncUI,
  };
})();
