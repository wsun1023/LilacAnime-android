/* 리퀴드 글래스 하단 탭 바 (Android, 폭 860px 이하, body.glass). iOS 26 탭 바처럼:
   - 바 가장자리가 그 아래 화면을 굴절시키고(SVG 변위 필터, 바의 ::before),
   - 선택된 탭 아래 무채색 알약(bead)이 스프링으로 미끄러지며,
   - 탭을 누르는 순간 알약이 맑은 렌즈로 부풀어 아이콘 위로 떠오르고, 끄는 동안 손가락을 따라가며 아래를 확대·굴절시킨다.
     손을 떼면 가장 가까운 탭으로 가라앉는다.
   모양은 glass.css가 정한다. 글래스가 꺼져 있거나 넓은 화면이면 구슬이 숨겨져 아무 일도 하지 않는다. */
(() => {
  'use strict';
  if (!document.documentElement.classList.contains('android')) return;

  const sidebar = document.querySelector('.sidebar');
  const nav = sidebar && sidebar.querySelector('nav');
  if (!nav) return;
  const tabs = () => [...nav.querySelectorAll('.nav')];

  const bead = document.createElement('span');
  bead.className = 'lg-bead';
  bead.setAttribute('aria-hidden', 'true');
  nav.prepend(bead);

  /* ---- 굴절 필터 두 개: 렌즈(가운데 확대 + 가장자리 휨)와 바(가장자리만 휨).
     Chromium만 backdrop-filter:url()을 지원하고, 못 쓰면 glass.css의 일반 blur 선언이 남는다. ---- */
  const SVGNS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(SVGNS, 'svg');
  svg.setAttribute('width', '0');
  svg.setAttribute('height', '0');
  svg.setAttribute('aria-hidden', 'true');
  svg.style.cssText = 'position:absolute;width:0;height:0;overflow:hidden;pointer-events:none';
  const filterMarkup = id =>
    `<filter id="${id}" x="0" y="0" width="100%" height="100%" color-interpolation-filters="sRGB">` +
    '<feImage x="0" y="0" result="map" preserveAspectRatio="none"/>' +
    '<feDisplacementMap in="SourceGraphic" in2="map" scale="0" xChannelSelector="R" yChannelSelector="G"/>' +
    '</filter>';
  svg.innerHTML = filterMarkup('lgRefract') + filterMarkup('lgBarRefract');
  document.body.appendChild(svg);
  const lensFx = { img: svg.querySelector('#lgRefract feImage'), disp: svg.querySelector('#lgRefract feDisplacementMap'), key: '' };
  const barFx = { img: svg.querySelector('#lgBarRefract feImage'), disp: svg.querySelector('#lgBarRefract feDisplacementMap'), key: '' };

  // 알약 모양 변위 맵. mag: 가운데 확대 정도(0이면 확대 없음), edge: 가장자리 굴절 띠 폭(px).
  function buildMap(fx, w, h, mag, edge) {
    w = Math.max(8, Math.round(w)); h = Math.max(8, Math.round(h));
    const key = `${w}x${h}`;
    if (key === fx.key) return;
    fx.key = key;
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const ctx = c.getContext('2d');
    const img = ctx.createImageData(w, h);
    const r = Math.min(w, h) / 2;
    edge = Math.min(edge, r * 0.9);
    const cx = w / 2, cy = h / 2;
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        const px = x + 0.5 - cx, py = y + 0.5 - cy;
        const qx = Math.abs(px) - (w / 2 - r);
        const qy = Math.abs(py) - (h / 2 - r);
        const sd = Math.hypot(Math.max(qx, 0), Math.max(qy, 0)) + Math.min(Math.max(qx, qy), 0) - r;
        const t = Math.min(1, Math.max(0, -sd / edge));       // 0: 테두리, 1: 안쪽
        const rim = Math.pow(1 - t, 2.2);                     // 볼록 렌즈처럼 테두리에서 급하게
        // 테두리의 법선 방향(가장 가까운 둥근 모서리 중심에서 바깥으로)
        let nx = Math.max(qx, 0) * Math.sign(px), ny = Math.max(qy, 0) * Math.sign(py);
        if (qx <= 0 && qy <= 0) { if (qx > qy) { nx = Math.sign(px); ny = 0; } else { nx = 0; ny = Math.sign(py); } }
        const nl = Math.hypot(nx, ny) || 1;
        nx /= nl; ny /= nl;
        // 바깥 픽셀이 안쪽을 샘플링하면 확대·휨이 된다.
        const dx = -(px / (w / 2)) * mag - nx * rim * (1 - mag);
        const dy = -(py / (h / 2)) * mag - ny * rim * (1 - mag);
        const i = (y * w + x) * 4;
        img.data[i] = Math.round(127.5 + Math.max(-1, Math.min(1, dx)) * 127.5);
        img.data[i + 1] = Math.round(127.5 + Math.max(-1, Math.min(1, dy)) * 127.5);
        img.data[i + 2] = 128;
        img.data[i + 3] = 255;
      }
    }
    ctx.putImageData(img, 0, 0);
    fx.img.setAttribute('width', w);
    fx.img.setAttribute('height', h);
    fx.img.setAttribute('href', c.toDataURL());
  }

  function buildBarMap() {
    const w = sidebar.offsetWidth, h = sidebar.offsetHeight;
    if (!w || !h) return;
    buildMap(barFx, w, h, 0, 18);
    barFx.disp.setAttribute('scale', '26');
  }

  /* ---- 스프링 ---- */
  const S = { x: 0, w: 0, vx: 0, vw: 0, tx: 0, tw: 0, lens: 0, vl: 0, tl: 0 };
  let raf = 0, last = 0, placed = false;

  const enabled = () => getComputedStyle(bead).display !== 'none';

  function step(now) {
    const dt = Math.min(0.032, (now - (last || now)) / 1000) || 0.016;
    last = now;
    const k = dragging ? 600 : 260, d = dragging ? 42 : 24;  // 놓을 때는 살짝 지나쳤다 돌아온다
    S.vx += (k * (S.tx - S.x) - d * S.vx) * dt; S.x += S.vx * dt;
    S.vw += (k * (S.tw - S.w) - d * S.vw) * dt; S.w += S.vw * dt;
    const kl = S.tl > S.lens ? 520 : 300, dl = S.tl > S.lens ? 26 : 22;
    S.vl += (kl * (S.tl - S.lens) - dl * S.vl) * dt; S.lens += S.vl * dt;
    render();
    const settled = Math.abs(S.tx - S.x) < 0.2 && Math.abs(S.vx) < 2 && Math.abs(S.tw - S.w) < 0.2 &&
      Math.abs(S.vw) < 2 && Math.abs(S.tl - S.lens) < 0.002 && Math.abs(S.vl) < 0.02;
    if (settled) {
      S.x = S.tx; S.w = S.tw; S.lens = S.tl; S.vx = S.vw = S.vl = 0;
      render();
      raf = 0; last = 0;
      return;
    }
    raf = requestAnimationFrame(step);
  }
  const kick = () => { if (!raf) raf = requestAnimationFrame(step); };

  function render() {
    // 렌즈는 옆으로 조금, 위아래로 많이 부풀어 바 밖으로 튀어나온다. 움직이는 속도만큼 늘어나고 눌린다.
    const v = Math.max(-1, Math.min(1, S.vx / 1600));
    const stretch = Math.abs(v) * 0.18;
    const L = Math.max(-0.2, S.lens);
    const sx = (1 + L * 0.22) * (1 + stretch);
    const sy = (1 + L * 0.38) * (1 - stretch * 0.6);
    bead.style.width = S.w.toFixed(2) + 'px';
    bead.style.transform = `translate3d(${S.x.toFixed(2)}px,0,0) scale(${sx.toFixed(4)},${sy.toFixed(4)})`;
    lensFx.disp.setAttribute('scale', (Math.max(0, S.lens) * 16).toFixed(1));
  }

  function moveTo(btn, instant) {
    if (!btn || !enabled()) return;
    S.tx = btn.offsetLeft; S.tw = btn.offsetWidth;
    buildMap(lensFx, btn.offsetWidth, btn.offsetHeight, 0.18, 14);
    if (instant || !placed) {
      S.x = S.tx; S.w = S.tw; S.vx = S.vw = 0; placed = true;
      render();
      return;
    }
    kick();
  }

  const activeTab = () => nav.querySelector('.nav.active') || tabs()[0];
  const syncToActive = instant => { if (pid == null) moveTo(activeTab(), instant); };
  const relayout = () => { placed = false; barFx.key = ''; lensFx.key = ''; if (enabled()) { buildBarMap(); syncToActive(true); } };

  // 탭은 app.js의 switchView가 .active로 바꾼다. 어떤 경로로 바뀌든 구슬이 따라간다.
  new MutationObserver(muts => {
    if (muts.some(m => m.target !== bead && m.attributeName === 'class' &&
      (m.oldValue || '').includes('active') !== m.target.classList.contains('active'))) syncToActive(false);
  }).observe(nav, { subtree: true, attributes: true, attributeFilter: ['class'], attributeOldValue: true });
  // body 클래스는 스크롤 중에도 바뀌므로(ott-scrolled) 바 모양에 영향을 주는 것만 본다.
  const bodySig = () => ['glass', 'light', 'player-mode'].map(c => document.body.classList.contains(c) ? 1 : 0).join('');
  let lastSig = bodySig();
  new MutationObserver(() => {
    const sig = bodySig();
    if (sig === lastSig) return;
    lastSig = sig;
    requestAnimationFrame(relayout);
  }).observe(document.body, { attributes: true, attributeFilter: ['class'] });
  addEventListener('resize', relayout);
  if (typeof ResizeObserver === 'function') new ResizeObserver(() => relayout()).observe(nav);

  /* ---- 누르기·끌기 ---- */
  let pid = null, glassPress = false, dragging = false, startX = 0, startY = 0, grabOffset = 0, swallowClick = false, swallowTimer = 0, hover = null, holdTimer = 0;
  const HOME_HOLD_MS = 420;
  const clearHold = () => { if (holdTimer) { clearTimeout(holdTimer); holdTimer = 0; } };

  function nearest(centerX) {
    let best = null, bestD = Infinity;
    for (const b of tabs()) {
      const d = Math.abs(b.offsetLeft + b.offsetWidth / 2 - centerX);
      if (d < bestD) { bestD = d; best = b; }
    }
    return best;
  }
  function setHover(btn) {
    if (btn === hover) return;
    if (hover) hover.classList.remove('lg-hover');
    hover = btn;
    if (hover) hover.classList.add('lg-hover');
  }
  const tick = ms => { try { navigator.vibrate && navigator.vibrate(ms); } catch {} };
  const navX = clientX => clientX - nav.getBoundingClientRect().left;
  function armSwallow() {
    swallowClick = true;
    clearTimeout(swallowTimer);
    swallowTimer = setTimeout(() => { swallowClick = false; }, 400);
  }
  function overTarget(target, ev) {
    if (!target || !ev) return false;
    if (typeof ev.clientX === 'number' && typeof ev.clientY === 'number') {
      const r = target.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        return ev.clientX >= r.left && ev.clientX <= r.right &&
          ev.clientY >= r.top - 16 && ev.clientY <= r.bottom + 16;
      }
      const hit = document.elementFromPoint(ev.clientX, ev.clientY);
      return hit instanceof Node && target.contains(hit);
    }
    return ev.target instanceof Node && target.contains(ev.target);
  }

  // Android WebView에서 꾹 누르면 텍스트 선택·contextmenu·pointercancel이 발생하고 click이 생략된다.
  nav.addEventListener('contextmenu', e => e.preventDefault());
  nav.addEventListener('touchstart', e => {
    if (e.cancelable && e.target.closest('.nav')) e.preventDefault();
  }, { passive: false });

  nav.addEventListener('pointerdown', e => {
    if (e.button > 0 || !e.isPrimary || pid != null) return;
    const btn = e.target.closest('.nav');
    if (!btn) return;
    swallowClick = false;
    clearTimeout(swallowTimer);
    clearHold();
    pid = e.pointerId;
    glassPress = enabled();
    dragging = false;
    startX = e.clientX;
    startY = e.clientY;
    if (glassPress) {
      // 누르는 순간 렌즈가 떠올라 누른 탭으로 간다.
      sidebar.classList.add('lg-pressing');
      setHover(btn);
      S.tl = 1;
      S.tx = btn.offsetLeft; S.tw = btn.offsetWidth;
      kick();
    } else {
      hover = btn;
    }
    // 홈 탭을 꾹 누르면 애니·만화·소설 전환 창을 연다.
    if (btn.dataset.view === 'home') {
      holdTimer = setTimeout(() => {
        holdTimer = 0;
        if (pid == null || dragging || hover !== btn) return;
        tick(15);
        armSwallow();
        release(false);
        window.dispatchEvent(new CustomEvent('lilac-home-longpress'));
      }, HOME_HOLD_MS);
    }
  });

  addEventListener('pointermove', e => {
    if (e.pointerId !== pid) return;
    if (holdTimer && Math.hypot(e.clientX - startX, e.clientY - startY) >= 10) clearHold();
    if (!glassPress) return;
    if (!dragging) {
      if (Math.abs(e.clientX - startX) < 6) return;
      clearHold();
      dragging = true;
      try { nav.setPointerCapture(pid); } catch {}
      const x = navX(startX);
      grabOffset = (x >= S.x && x <= S.x + S.w) ? x - S.x : S.w / 2;
    }
    const maxX = nav.clientWidth - S.w;
    const x = navX(e.clientX) - grabOffset;
    S.tx = x < 0 ? x / 3 : x > maxX ? maxX + (x - maxX) / 3 : x;   // 양 끝은 고무줄처럼
    const target = nearest(S.tx + S.w / 2);
    if (target && hover && target !== hover) tick(5);
    setHover(target);
    if (target) S.tw = target.offsetWidth;
    kick();
  }, true);

  function release(commit, ev) {
    clearHold();
    if (pid == null) return;
    try { nav.releasePointerCapture(pid); } catch {}
    pid = null;
    const target = hover;
    const wasGlass = glassPress;
    const wasDragging = dragging;
    glassPress = false;
    dragging = false;
    if (wasGlass) {
      sidebar.classList.remove('lg-pressing');
      setHover(null);
      S.tl = 0;
    } else {
      hover = null;
    }
    const tapped = !wasDragging && overTarget(target, ev);
    if (wasDragging) {
      // 끌기 뒤에 오는 진짜 click은 처음 누른 탭으로 가버리므로 막고, 고른 탭을 직접 누른다.
      armSwallow();
      if (commit && target && !target.classList.contains('active')) { tick(8); target.click(); }
    } else if (commit && tapped) {
      // 꾹 누른 뒤 떼면 브라우저 click이 생략되므로 직접 눌러 전환한다(뒤이은 신뢰 click은 중복 방지).
      armSwallow();
      target.click();
    }
    if (wasGlass) moveTo(commit && target && (wasDragging || tapped) ? target : activeTab(), false);
  }

  // 손가락이 바 밖에서 떨어져도 놓친 적이 없도록 window에서 받는다.
  addEventListener('pointerup', e => { if (e.pointerId === pid) release(true, e); }, true);
  addEventListener('pointercancel', e => { if (e.pointerId === pid) release(false); }, true);
  addEventListener('blur', () => release(false));
  nav.addEventListener('click', e => {
    if (swallowClick && e.isTrusted) { e.stopImmediatePropagation(); e.preventDefault(); swallowClick = false; clearTimeout(swallowTimer); }
  }, true);

  requestAnimationFrame(relayout);
})();
