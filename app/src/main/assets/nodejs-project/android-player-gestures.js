(function () {
  'use strict';

  const player = document.getElementById('immersivePlayer');
  const video = document.getElementById('video');
  if (!player || !video) return;

  const DOUBLE_TAP_WINDOW_MS = 270;
  const SINGLE_TAP_DELAY_MS = 230;
  const CHAIN_SEEK_WINDOW_MS = 780;
  const HOLD_SPEED_MS = 380;
  const DRAG_THRESHOLD_PX = 16;
  const EDGE_SAFE_X = 24;
  const EDGE_SAFE_Y = 28;

  const IGNORED_SELECTOR = [
    'button', 'input', 'select', 'textarea', 'a', 'label',
    '.player-top', '.player-bottom', '.player-settings', '.episode-panel',
    '#skipNow', '#subtitleOffer', '#unlockPlayer',
    '.region-picker', '.cleanup-learning'
  ].join(',');

  // Create mobile gesture HUD overlays inside #immersivePlayer
  function makeRipple(side) {
    const el = document.createElement('div');
    el.className = `touch-seek-ripple ${side}`;
    el.setAttribute('aria-hidden', 'true');
    const chevrons = side === 'left'
      ? '<span class="chev c3">‹</span><span class="chev c2">‹</span><span class="chev c1">‹</span>'
      : '<span class="chev c1">›</span><span class="chev c2">›</span><span class="chev c3">›</span>';
    el.innerHTML = `<div class="touch-seek-inner"><div class="touch-seek-chevrons">${chevrons}</div><b class="touch-seek-delta"></b><small class="touch-seek-time"></small></div>`;
    player.appendChild(el);
    return el;
  }

  const rippleLeft = makeRipple('left');
  const rippleRight = makeRipple('right');

  const centerPulse = document.createElement('div');
  centerPulse.className = 'touch-center-pulse';
  centerPulse.setAttribute('aria-hidden', 'true');
  player.appendChild(centerPulse);

  const gestureHud = document.createElement('div');
  gestureHud.className = 'touch-gesture-hud';
  gestureHud.setAttribute('aria-hidden', 'true');
  player.appendChild(gestureHud);

  const SUN_SVG = '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="4"/><path d="M12 2v2.5M12 19.5V22M4.93 4.93l1.77 1.77M17.3 17.3l1.77 1.77M2 12h2.5M19.5 12H22M4.93 19.07l1.77-1.77M17.3 6.7l1.77-1.77"/></svg>';
  const VOL_ON_SVG = '<svg viewBox="0 0 24 24"><path d="M5 9v6h4l5 4V5L9 9H5Zm12 1a3 3 0 0 1 0 4m2-7a7 7 0 0 1 0 10"/></svg>';
  const VOL_OFF_SVG = '<svg viewBox="0 0 24 24"><path d="M5 9v6h4l5 4V5L9 9H5Zm12 1 4 4m0-4-4 4"/></svg>';
  const PLAY_SVG = '<svg viewBox="0 0 24 24"><path d="m8 5 11 7-11 7Z" fill="currentColor" stroke="none"/></svg>';
  const PAUSE_SVG = '<svg viewBox="0 0 24 24"><path d="M8 5v14M16 5v14" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"/></svg>';

  function isLocked() {
    return player.classList.contains('locked');
  }

  function isDrawerOpen() {
    const ps = document.getElementById('playerSettings');
    const ep = document.getElementById('episodePanel');
    return Boolean((ps && ps.classList.contains('open')) || (ep && ep.classList.contains('open')));
  }

  function closeDrawers() {
    if (typeof window.openPlayerSettings === 'function') {
      window.openPlayerSettings(false);
    } else {
      document.getElementById('playerSettings')?.classList.remove('open');
      document.getElementById('episodePanel')?.classList.remove('open');
    }
  }

  function flashUnlock() {
    if (typeof window.flashUnlockButton === 'function') {
      window.flashUnlockButton();
      return;
    }
    const btn = document.getElementById('unlockPlayer');
    if (btn) btn.classList.remove('hidden');
  }

  function toggleControls() {
    if (isLocked()) {
      flashUnlock();
      return;
    }
    if (isDrawerOpen()) {
      closeDrawers();
      return;
    }
    if (player.classList.contains('controls-visible')) {
      if (typeof controlsTimer !== 'undefined') clearTimeout(controlsTimer);
      player.classList.remove('controls-visible');
    } else if (typeof showPlayerControls === 'function') {
      showPlayerControls();
    } else {
      player.classList.add('controls-visible');
    }
  }

  function getSeekStep() {
    return Math.max(1, Number(localStorage.getItem('seekSeconds') || 10));
  }

  function getDuration() {
    if (typeof playbackDuration === 'function') return playbackDuration();
    return Number.isFinite(video.duration) && video.duration > 0 ? video.duration : 0;
  }

  function fmtTime(sec) {
    if (typeof formatTime === 'function') return formatTime(sec);
    const s = Math.max(0, Math.floor(sec || 0));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    return h
      ? `${h}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`
      : `${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
  }

  function doSeek(targetTime) {
    if (typeof seekPlayer === 'function') {
      seekPlayer(targetTime);
    } else {
      video.currentTime = targetTime;
    }
  }

  // Visual helpers
  let rippleTimerLeft = null;
  let rippleTimerRight = null;
  function showRipple(side, totalDelta, targetTime) {
    const isLeft = side === 'left';
    const el = isLeft ? rippleLeft : rippleRight;
    const other = isLeft ? rippleRight : rippleLeft;
    other.classList.remove('show');

    el.querySelector('.touch-seek-delta').textContent = `${totalDelta > 0 ? '+' : '−'}${Math.abs(totalDelta)}초`;
    el.querySelector('.touch-seek-time').textContent = fmtTime(targetTime);
    el.classList.remove('pulse');
    void el.offsetWidth;
    el.classList.add('show', 'pulse');

    if (isLeft) {
      clearTimeout(rippleTimerLeft);
      rippleTimerLeft = setTimeout(() => el.classList.remove('show', 'pulse'), 780);
    } else {
      clearTimeout(rippleTimerRight);
      rippleTimerRight = setTimeout(() => el.classList.remove('show', 'pulse'), 780);
    }
  }

  let centerPulseTimer = null;
  function flashCenterPulse(isPlayingNow) {
    centerPulse.innerHTML = isPlayingNow ? PLAY_SVG : PAUSE_SVG;
    centerPulse.classList.remove('show');
    void centerPulse.offsetWidth;
    centerPulse.classList.add('show');
    clearTimeout(centerPulseTimer);
    centerPulseTimer = setTimeout(() => centerPulse.classList.remove('show'), 520);
  }

  let hudTimer = null;
  function showMeterHud(kind, ratio) {
    const pct = Math.round(Math.max(0, Math.min(1, ratio)) * 100);
    const icon = kind === 'brightness' ? SUN_SVG : (pct === 0 ? VOL_OFF_SVG : VOL_ON_SVG);
    const label = kind === 'brightness' ? '밝기' : '볼륨';
    gestureHud.className = 'touch-gesture-hud meter show';
    gestureHud.innerHTML = `<span class="hud-icon">${icon}</span><span class="hud-label">${label}</span><div class="hud-bar"><i style="width:${pct}%"></i></div><b class="hud-val">${pct}%</b>`;
    clearTimeout(hudTimer);
  }

  function showScrubHud(target, duration, delta) {
    const pct = duration > 0 ? Math.max(0, Math.min(100, (target / duration) * 100)) : 0;
    const rounded = Math.round(delta);
    const sign = rounded >= 0 ? '+' : '−';
    gestureHud.className = 'touch-gesture-hud scrub show';
    gestureHud.innerHTML = `<div class="hud-scrub-top"><b>${fmtTime(target)}</b><span>/ ${fmtTime(duration)}</span><em>${sign}${Math.abs(rounded)}초</em></div><div class="hud-bar"><i style="width:${pct.toFixed(1)}%"></i></div>`;
    clearTimeout(hudTimer);
  }

  function hideHudSoon(delay = 650) {
    clearTimeout(hudTimer);
    hudTimer = setTimeout(() => {
      gestureHud.classList.remove('show');
    }, delay);
  }

  // Gesture state
  let activeTouchId = null;
  let startX = 0;
  let startY = 0;
  let startRect = null;
  let edgeSafe = true;
  let gesture = 'none'; // 'none' | 'speed' | 'scrub' | 'brightness' | 'volume'

  let holdTimer = null;
  let savedRate = 1;
  let speedBoosted = false;

  let singleTapTimer = null;
  let lastTap = null; // { side, at }
  let chainSide = '';
  let chainTotal = 0;
  let chainUntil = 0;

  let scrubStartTime = 0;
  let scrubDuration = 0;
  let scrubTarget = 0;

  let cachedBrightness = 0.5;
  let cachedVolume = 0.5;
  let dragBaseVal = 0.5;
  let lastDeviceSyncAt = 0;

  function stopTouchSpeedBoost() {
    clearTimeout(holdTimer);
    holdTimer = null;
    if (!speedBoosted) return;
    speedBoosted = false;
    const badge = document.getElementById('playerSpeedBoost');
    if (badge) badge.classList.add('hidden');
    if (video.playbackRate === 2) {
      video.playbackRate = savedRate;
    }
  }

  function zoneOf(clientX, rect) {
    const rel = (clientX - rect.left) / Math.max(1, rect.width);
    if (rel < 0.38) return 'left';
    if (rel > 0.62) return 'right';
    return 'center';
  }

  function performDoubleSeek(side) {
    const step = getSeekStep();
    const delta = side === 'left' ? -step : step;
    const duration = getDuration();
    const base = Number.isFinite(video.currentTime) ? video.currentTime : 0;
    const target = Math.max(0, Math.min(duration || Infinity, base + delta));

    const now = Date.now();
    if (chainSide === side && now < chainUntil) {
      chainTotal += delta;
    } else {
      chainSide = side;
      chainTotal = delta;
    }
    chainUntil = now + CHAIN_SEEK_WINDOW_MS;

    doSeek(target);
    showRipple(side, chainTotal, target);
    try { navigator.vibrate?.(10); } catch {}
  }

  function syncBrightness(val, force = false) {
    cachedBrightness = Math.max(0.01, Math.min(1, val));
    const now = Date.now();
    if (force || now - lastDeviceSyncAt >= 35) {
      lastDeviceSyncAt = now;
      window.__lilacDevice?.setBrightness(cachedBrightness);
    }
  }

  function syncVolume(val, force = false) {
    cachedVolume = Math.max(0, Math.min(1, val));
    if (cachedVolume > 0 && video.muted) {
      video.muted = false;
    }
    const now = Date.now();
    if (force || now - lastDeviceSyncAt >= 35) {
      lastDeviceSyncAt = now;
      window.__lilacDevice?.setVolume(cachedVolume);
    }
  }

  function refreshDeviceLevels() {
    window.__lilacDevice?.getBrightness().then((r) => {
      if (r && typeof r.brightness === 'number' && Number.isFinite(r.brightness)) {
        cachedBrightness = r.brightness;
      }
    }).catch(() => {});
    window.__lilacDevice?.getVolume().then((r) => {
      if (r && typeof r.volume === 'number' && Number.isFinite(r.volume)) {
        cachedVolume = r.volume;
      }
    }).catch(() => {});
  }

  player.addEventListener('touchstart', (event) => {
    if (!document.body.classList.contains('player-mode') || player.classList.contains('casting')) return;
    if (event.touches.length !== 1) {
      // Multi-touch cancels any active single-finger gesture
      activeTouchId = null;
      stopTouchSpeedBoost();
      if (gesture !== 'none') hideHudSoon(200);
      gesture = 'none';
      return;
    }
    if (event.target?.closest?.(IGNORED_SELECTOR)) return;

    const touch = event.changedTouches[0];
    startRect = player.getBoundingClientRect();
    startX = touch.clientX;
    startY = touch.clientY;
    activeTouchId = touch.identifier;
    gesture = 'none';

    const relX = startX - startRect.left;
    const relY = startY - startRect.top;
    edgeSafe = (
      relX >= EDGE_SAFE_X &&
      relX <= startRect.width - EDGE_SAFE_X &&
      relY >= EDGE_SAFE_Y &&
      relY <= startRect.height - EDGE_SAFE_Y
    );

    // Pre-fetch live levels in case user begins a vertical swipe
    if (!isLocked() && !isDrawerOpen() && edgeSafe) {
      refreshDeviceLevels();
    }

    // Long-press 2.0x speed boost on touch (when playing & unlocked)
    clearTimeout(holdTimer);
    if (!isLocked() && !isDrawerOpen() && !video.paused && !video.ended) {
      holdTimer = setTimeout(() => {
        if (activeTouchId === null || gesture !== 'none' || isLocked() || isDrawerOpen() || video.paused || video.ended) return;
        gesture = 'speed';
        savedRate = video.playbackRate || 1;
        video.playbackRate = 2;
        speedBoosted = true;
        const badge = document.getElementById('playerSpeedBoost');
        if (badge) {
          badge.textContent = '2.0x 배속';
          badge.classList.remove('hidden');
        }
        try { navigator.vibrate?.(16); } catch {}
      }, HOLD_SPEED_MS);
    }
  }, { passive: true });

  player.addEventListener('touchmove', (event) => {
    if (activeTouchId === null || !startRect) return;
    let touch = null;
    for (let i = 0; i < event.changedTouches.length; i++) {
      if (event.changedTouches[i].identifier === activeTouchId) {
        touch = event.changedTouches[i];
        break;
      }
    }
    if (!touch) return;

    const dx = touch.clientX - startX;
    const dy = touch.clientY - startY;
    const absX = Math.abs(dx);
    const absY = Math.abs(dy);

    if (gesture === 'speed') {
      event.preventDefault();
      return;
    }

    if (gesture === 'none') {
      if (absX < DRAG_THRESHOLD_PX && absY < DRAG_THRESHOLD_PX) return;
      clearTimeout(holdTimer);
      holdTimer = null;

      if (isLocked() || isDrawerOpen() || !edgeSafe) {
        activeTouchId = null;
        return;
      }

      if (absX > absY * 1.3) {
        const dur = getDuration();
        if (!dur) {
          activeTouchId = null;
          return;
        }
        gesture = 'scrub';
        scrubDuration = dur;
        scrubStartTime = Number.isFinite(video.currentTime) ? video.currentTime : 0;
        scrubTarget = scrubStartTime;
      } else if (absY > absX * 1.3) {
        const isLeftHalf = (startX - startRect.left) < startRect.width * 0.5;
        gesture = isLeftHalf ? 'brightness' : 'volume';
        dragBaseVal = isLeftHalf ? cachedBrightness : cachedVolume;
        lastDeviceSyncAt = 0;
      } else {
        return;
      }
    }

    event.preventDefault();

    if (gesture === 'scrub') {
      const span = Math.min(180, Math.max(60, scrubDuration * 0.12));
      const delta = (dx / Math.max(1, startRect.width)) * span;
      scrubTarget = Math.max(0, Math.min(scrubDuration, scrubStartTime + delta));
      showScrubHud(scrubTarget, scrubDuration, scrubTarget - scrubStartTime);
    } else if (gesture === 'brightness') {
      const delta = (-dy) / Math.max(160, startRect.height * 0.62);
      const next = Math.max(0.01, Math.min(1, dragBaseVal + delta));
      syncBrightness(next);
      showMeterHud('brightness', next);
    } else if (gesture === 'volume') {
      const delta = (-dy) / Math.max(160, startRect.height * 0.62);
      const next = Math.max(0, Math.min(1, dragBaseVal + delta));
      syncVolume(next);
      showMeterHud('volume', next);
    }
  }, { passive: false });

  function handleTouchEnd(event, canceled) {
    if (activeTouchId === null) return;
    let touch = null;
    for (let i = 0; i < event.changedTouches.length; i++) {
      if (event.changedTouches[i].identifier === activeTouchId) {
        touch = event.changedTouches[i];
        break;
      }
    }
    if (!touch) return;

    const currentGesture = gesture;
    const rect = startRect;
    activeTouchId = null;
    gesture = 'none';
    clearTimeout(holdTimer);
    holdTimer = null;

    if (currentGesture === 'speed') {
      stopTouchSpeedBoost();
      if (!canceled) event.preventDefault();
      return;
    }

    if (currentGesture === 'scrub') {
      if (!canceled && scrubDuration > 0) {
        doSeek(scrubTarget);
        event.preventDefault();
      }
      hideHudSoon(450);
      return;
    }

    if (currentGesture === 'brightness') {
      syncBrightness(cachedBrightness, true);
      hideHudSoon(650);
      if (!canceled) event.preventDefault();
      return;
    }

    if (currentGesture === 'volume') {
      syncVolume(cachedVolume, true);
      hideHudSoon(650);
      if (!canceled) event.preventDefault();
      return;
    }

    if (canceled || !rect) return;

    // Prevent synthetic browser click so #video click handler never double-toggles controls
    event.preventDefault();

    // Immediate response when locked or when a drawer is open
    if (isLocked()) {
      flashUnlock();
      return;
    }
    if (isDrawerOpen()) {
      closeDrawers();
      return;
    }

    const now = Date.now();
    const side = zoneOf(touch.clientX, rect);

    // Rapid-fire chain seek: subsequent single taps on same side keep adding -10s / +10s immediately
    if ((side === 'left' || side === 'right') && chainSide === side && now < chainUntil) {
      clearTimeout(singleTapTimer);
      lastTap = null;
      performDoubleSeek(side);
      return;
    }

    // Double-tap check
    if (lastTap && lastTap.side === side && now - lastTap.at <= DOUBLE_TAP_WINDOW_MS) {
      clearTimeout(singleTapTimer);
      lastTap = null;
      if (side === 'left' || side === 'right') {
        performDoubleSeek(side);
      } else {
        // Center double-tap: Play / Pause
        if (video.paused) {
          video.play().catch(() => {});
          flashCenterPulse(true);
        } else {
          video.pause();
          flashCenterPulse(false);
        }
        try { navigator.vibrate?.(10); } catch {}
      }
      return;
    }

    // Single tap: wait briefly for potential 2nd tap before toggling playback info/controls
    lastTap = { side, at: now };
    clearTimeout(singleTapTimer);
    singleTapTimer = setTimeout(() => {
      lastTap = null;
      toggleControls();
    }, SINGLE_TAP_DELAY_MS);
  }

  player.addEventListener('touchend', (e) => handleTouchEnd(e, false), { passive: false });
  player.addEventListener('touchcancel', (e) => handleTouchEnd(e, true), { passive: true });

  // Safety resets & keep-screen-on while playing (works in both portrait and landscape)
  function updateKeepScreenOn() {
    const active = document.body.classList.contains('player-mode') && !video.paused && !video.ended;
    window.__lilacDevice?.setKeepScreenOn(active);
  }

  video.addEventListener('playing', () => {
    updateKeepScreenOn();
    refreshDeviceLevels();
  });
  for (const ev of ['pause', 'ended', 'emptied']) {
    video.addEventListener(ev, () => {
      stopTouchSpeedBoost();
      updateKeepScreenOn();
    });
  }
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) stopTouchSpeedBoost();
  });

  // Restore system brightness & release keep-screen-on when leaving player
  document.getElementById('playerBack')?.addEventListener('click', () => {
    stopTouchSpeedBoost();
    clearTimeout(singleTapTimer);
    chainUntil = 0;
    window.__lilacDevice?.resetBrightness();
    window.__lilacDevice?.setKeepScreenOn(false);
  });
})();
