/* 리퀴드 글래스 하단 탭 바 (Android, 폭 860px 이하, body.glass).
   선택된 탭 아래에 유리 구슬(bead) 하나가 스프링으로 미끄러져 다니고, 바를 누른 채 좌우로 끌면
   구슬이 손가락을 따라오며 커지고(렌즈) 아래 아이콘을 굴절시킨다. 손을 떼면 가장 가까운 탭으로 이동한다.
   모양은 glass.css의 .lg-bead 규칙이 정한다. 글래스가 꺼져 있거나 넓은 화면이면 구슬이 숨겨져 아무 일도 하지 않는다. */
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

  /* ---- 굴절 필터: 구슬 크기에 맞춘 변위 맵(가운데는 확대, 가장자리는 휘어짐). Chromium만 backdrop-filter:url()을 지원하고,
     못 쓰면 glass.css의 일반 blur 선언이 그대로 남는다. ---- */
  const SVGNS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(SVGNS, 'svg');
  svg.setAttribute('width', '0');
  svg.setAttribute('height', '0');
  svg.setAttribute('aria-hidden', 'true');
  svg.style.cssText = 'position:absolute;width:0;height:0;overflow:hidden;pointer-events:none';
  svg.innerHTML =
    '<filter id="lgRefract" x="0" y="0" width="100%" height="100%" color-interpolation-filters="sRGB">' +
    '<feImage id="lgRefractMap" x="0" y="0" result="map" preserveAspectRatio="none"/>' +
    '<feDisplacementMap in="SourceGraphic" in2="map" scale="0" xChannelSelector="R" yChannelSelector="G" result="bent"/>' +
    '<feGaussianBlur in="bent" stdDeviation="0.35"/>' +
    '</filter>';
  document.body.appendChild(svg);
  const feImage = svg.querySelector('#lgRefractMap');
  const feDisp = svg.querySelector('feDisplacementMap');
  let mapKey = '';

  function buildMap(w, h) {
    w = Math.max(8, Math.round(w)); h = Math.max(8, Math.round(h));
    const key = w + 'x' + h;
    if (key === mapKey) return;
    mapKey = key;
    const c = document.createElement('canvas');
    c.width = w; c.height = h;
    const ctx = c.getContext('2d');
    const img = ctx.createImageData(w, h);
    const r = Math.min(w, h) / 2;          // 알약 모양 반지름
    const edge = Math.min(14, r * 0.8);    // 가장자리 굴절 띠 폭
    const cx = w / 2, cy = h / 2;
    for (let y = 0; y < h; y++) {
      for (let x = 0; x < w; x++) {
        // 둥근 사각형까지의 부호 거리(안쪽이 음수)
        const qx = Math.abs(x + 0.5 - cx) - (w / 2 - r);
        const qy = Math.abs(y + 0.5 - cy) - (h / 2 - r);
        const outside = Math.hypot(Math.max(qx, 0), Math.max(qy, 0));
        const sd = outside + Math.min(Math.max(qx, qy), 0) - r;
        const depth = Math.min(1, Math.max(0, -sd / edge)); // 0: 테두리, 1: 안쪽
        const rim = 1 - depth * depth * (3 - 2 * depth);    // 테두리에서 강하게
        // 가운데를 향하는 방향(정규화)
        let nx = (x + 0.5 - cx) / (w / 2), ny = (y + 0.5 - cy) / (h / 2);
        // 확대: 바깥쪽 픽셀이 안쪽을 샘플링 → 선형 성분. 테두리: 더 세게 안쪽으로.
        const mag = 0.28 + rim * 0.72;
        const dx = -nx * mag, dy = -ny * mag;
        const i = (y * w + x) * 4;
        img.data[i] = Math.round(127.5 + dx * 127.5);
        img.data[i + 1] = Math.round(127.5 + dy * 127.5);
        img.data[i + 2] = 128;
        img.data[i + 3] = 255;
      }
    }
    ctx.putImageData(img, 0, 0);
    feImage.setAttribute('width', w);
    feImage.setAttribute('height', h);
    feImage.setAttribute('href', c.toDataURL());
  }

  /* ---- 스프링 ---- */
  const S = { x: 0, w: 0, vx: 0, vw: 0, tx: 0, tw: 0, lens: 0, vl: 0, tl: 0 };
  let raf = 0, last = 0, placed = false;

  function enabled() {
    return getComputedStyle(bead).display !== 'none';
  }

  function geom(btn) {
    return { x: btn.offsetLeft, w: btn.offsetWidth };
  }

  function step(now) {
    const dt = Math.min(0.032, (now - (last || now)) / 1000) || 0.016;
    last = now;
    const k = dragging ? 520 : 300, d = dragging ? 38 : 26; // 끌 때는 더 단단히 따라온다
    const ax = k * (S.tx - S.x) - d * S.vx;
    const aw = k * (S.tw - S.w) - d * S.vw;
    const al = 380 * (S.tl - S.lens) - 30 * S.vl;
    S.vx += ax * dt; S.x += S.vx * dt;
    S.vw += aw * dt; S.w += S.vw * dt;
    S.vl += al * dt; S.lens += S.vl * dt;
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

  function kick() { if (!raf) raf = requestAnimationFrame(step); }

  function render() {
    // 속도만큼 늘어나고 눌리는 젤리 느낌. 렌즈일 때는 전체가 부풀어 오른다.
    const v = Math.max(-1, Math.min(1, S.vx / 1400));
    const stretch = Math.abs(v) * 0.22;
    const grow = 1 + S.lens * 0.16;
    const sx = grow * (1 + stretch);
    const sy = grow * (1 - stretch * 0.55) + S.lens * 0.08;
    bead.style.width = S.w.toFixed(2) + 'px';
    bead.style.transform = `translate3d(${S.x.toFixed(2)}px,0,0) scale(${sx.toFixed(4)},${sy.toFixed(4)})`;
    bead.style.setProperty('--lg-lens', Math.max(0, Math.min(1, S.lens)).toFixed(3));
    feDisp.setAttribute('scale', (S.lens * 18 + 4).toFixed(1));
  }

  function moveTo(btn, instant) {
    if (!btn || !enabled()) return;
    const g = geom(btn);
    S.tx = g.x; S.tw = g.w;
    buildMap(g.w, btn.offsetHeight);
    if (instant || !placed) {
      S.x = S.tx; S.w = S.tw; S.vx = S.vw = 0; placed = true;
      render();
      return;
    }
    kick();
  }

  const activeTab = () => nav.querySelector('.nav.active') || tabs()[0];
  const syncToActive = instant => { if (!dragging) moveTo(activeTab(), instant); };

  // 탭은 app.js의 switchView가 .active로 바꾼다. 어떤 경로로 바뀌든 구슬이 따라간다.
  new MutationObserver(muts => {
    if (muts.some(m => m.target !== bead)) syncToActive(false);
  }).observe(nav, { subtree: true, attributes: true, attributeFilter: ['class'] });
  // 글래스 켜고 끄기, 화면 회전, 플레이어에서 돌아올 때 바가 다시 그려지는 경우.
  // body 클래스는 스크롤 중에도 바뀌므로(ott-scrolled) 바 모양에 영향을 주는 것만 본다.
  const bodySig = () => ['glass', 'light', 'player-mode'].map(c => document.body.classList.contains(c) ? 1 : 0).join('');
  let lastSig = bodySig();
  new MutationObserver(() => {
    const sig = bodySig();
    if (sig === lastSig) return;
    lastSig = sig;
    placed = false;
    requestAnimationFrame(() => syncToActive(true));
  }).observe(document.body, { attributes: true, attributeFilter: ['class'] });
  addEventListener('resize', () => { placed = false; mapKey = ''; syncToActive(true); });
  if (typeof ResizeObserver === 'function') new ResizeObserver(() => { placed = false; syncToActive(true); }).observe(nav);

  /* ---- 끌어서 고르기 ---- */
  let dragging = false, pressed = null, startX = 0, grabOffset = 0, pid = null, swallowClick = false;
  let hover = null;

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

  function navX(clientX) { return clientX - nav.getBoundingClientRect().left; }

  nav.addEventListener('pointerdown', e => {
    if (!enabled() || e.button > 0 || !e.isPrimary) return;
    pressed = e.target.closest('.nav');
    if (!pressed) return;
    pid = e.pointerId;
    startX = e.clientX;
    // 구슬 위를 잡았으면 잡은 지점을 유지, 아니면 구슬 가운데가 손가락으로 온다.
    const x = navX(e.clientX);
    grabOffset = (x >= S.x && x <= S.x + S.w) ? x - S.x : S.w / 2;
  });

  nav.addEventListener('pointermove', e => {
    if (e.pointerId !== pid || !pressed) return;
    if (!dragging) {
      if (Math.abs(e.clientX - startX) < 8) return;
      dragging = true;
      try { nav.setPointerCapture(pid); } catch {}
      sidebar.classList.add('lg-dragging');
      S.tl = 1;
      if (navigator.vibrate) try { navigator.vibrate(8); } catch {}
    }
    const maxX = nav.clientWidth - S.w;
    const x = navX(e.clientX) - grabOffset;
    // 양 끝에서는 고무줄처럼 덜 따라간다.
    S.tx = x < 0 ? x / 3 : x > maxX ? maxX + (x - maxX) / 3 : x;
    const target = nearest(S.tx + S.w / 2);
    if (target && target !== hover && hover && navigator.vibrate) try { navigator.vibrate(4); } catch {}
    setHover(target);
    if (target) { S.tw = target.offsetWidth; }
    kick();
  });

  function release(commit) {
    if (pid == null) return;
    try { nav.releasePointerCapture(pid); } catch {}
    pid = null;
    if (dragging) {
      const target = hover || activeTab();
      dragging = false;
      sidebar.classList.remove('lg-dragging');
      setHover(null);
      S.tl = 0;
      swallowClick = true; // 끌기 뒤에 오는 click은 처음 누른 탭으로 가버리므로 막는다.
      setTimeout(() => { swallowClick = false; }, 350);
      if (commit && target && !target.classList.contains('active')) target.click();
      moveTo(commit ? target : activeTab(), false);
    }
    pressed = null;
  }

  nav.addEventListener('pointerup', e => { if (e.pointerId === pid) release(true); });
  nav.addEventListener('pointercancel', e => { if (e.pointerId === pid) release(false); });
  nav.addEventListener('click', e => {
    if (swallowClick && e.isTrusted) { e.stopImmediatePropagation(); e.preventDefault(); swallowClick = false; }
  }, true);

  // 처음 배치: 레이아웃과 글래스 클래스가 잡힌 뒤.
  requestAnimationFrame(() => syncToActive(true));
})();
