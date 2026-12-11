/* Android WebView: 버튼을 꾹 눌렀다 떼면 브라우저가 이를 long-press로 보고 click을 보내지 않는다.
   그래서 설정·재생 같은 버튼을 조금만 오래 눌러도 아무 반응이 없었다. 여기서는
   - 버튼 위에서 contextmenu(꾹 누르기 메뉴)와 텍스트 선택을 막고,
   - 손가락이 거의 움직이지 않은 채 일정 시간 이상 눌렀다가 같은 버튼 위에서 떼면 click을 직접 보낸다.
     뒤이어 브라우저가 click을 보내더라도 한 번만 눌리도록 그 click은 버린다.
   짧은 탭은 건드리지 않고 브라우저의 click을 그대로 쓴다. 하단 탭 바처럼 touchstart를 스스로 처리하는 곳은 제외한다. */
(() => {
  'use strict';
  if (!document.documentElement.classList.contains('android')) return;

  const CLICKABLE = [
    'button', 'a[href]', 'summary', 'label',
    'input[type="checkbox"]', 'input[type="radio"]', 'input[type="button"]', 'input[type="submit"]', 'input[type="reset"]',
    '[role="button"]', '[role="tab"]', '[role="radio"]', '[role="switch"]', '[role="checkbox"]',
    '[role="menuitem"]', '[role="option"]', '[onclick]',
  ].join(',');
  // 글자를 고르거나 고유한 길게 누르기 동작이 있는 곳은 그대로 둔다.
  const SKIP = 'input:not([type="checkbox"]):not([type="radio"]):not([type="button"]):not([type="submit"]):not([type="reset"]),' +
    'textarea, select, [contenteditable=""], [contenteditable="true"], .sidebar nav';

  const HOLD_MS = 280;        // 이보다 짧은 탭은 브라우저 click에 맡긴다.
  const MOVE_PX = 10;         // 이만큼 움직이면 스크롤로 보고 포기한다.

  let press = null;           // { id, el, target, x, y, at }
  let swallowUntil = 0;
  let swallowEl = null;

  const clickableOf = node => {
    const el = node instanceof Element ? node : node && node.parentElement;
    if (!el || el.closest(SKIP)) return null;
    const hit = el.closest(CLICKABLE);
    if (!hit || hit.matches(':disabled') || hit.getAttribute('aria-disabled') === 'true') return null;
    return hit;
  };

  // 버튼 위에서는 꾹 누르기 메뉴가 뜨지 않게 한다(뜨면 터치가 취소되어 떼는 순간을 알 수 없다).
  document.addEventListener('contextmenu', e => {
    if (clickableOf(e.target)) e.preventDefault();
  });

  // bubble 단계에서 받아, 하단 탭 바처럼 이미 preventDefault로 직접 처리한 터치는 건드리지 않는다.
  addEventListener('touchstart', e => {
    press = null;
    if (e.defaultPrevented || e.touches.length !== 1) return;
    const t = e.changedTouches[0];
    const el = clickableOf(e.target);
    if (!el) return;
    press = { id: t.identifier, el, target: e.target, x: t.clientX, y: t.clientY, at: performance.now() };
  }, { passive: true });

  addEventListener('touchmove', e => {
    if (!press) return;
    for (const t of e.changedTouches) {
      if (t.identifier === press.id && Math.hypot(t.clientX - press.x, t.clientY - press.y) > MOVE_PX) { press = null; return; }
    }
  }, { passive: true });

  addEventListener('touchcancel', () => { press = null; }, { passive: true });

  addEventListener('touchend', e => {
    const p = press;
    press = null;
    if (!p || e.touches.length) return;
    const t = [...e.changedTouches].find(c => c.identifier === p.id);
    if (!t || performance.now() - p.at < HOLD_MS) return;
    if (!p.el.isConnected || clickableOf(p.target) !== p.el) return;
    const under = document.elementFromPoint(t.clientX, t.clientY);
    if (!under || !p.el.contains(under)) return;
    // 브라우저가 뒤늦게 click을 보내더라도 두 번 눌리지 않게 막는다.
    if (e.cancelable) e.preventDefault();
    else { swallowEl = p.el; swallowUntil = performance.now() + 400; }
    const target = p.target.isConnected ? p.target : p.el;
    target.dispatchEvent(new MouseEvent('click', {
      bubbles: true, cancelable: true, composed: true, view: window, detail: 1,
      clientX: t.clientX, clientY: t.clientY, screenX: t.screenX, screenY: t.screenY,
    }));
  }, { passive: false });

  addEventListener('click', e => {
    if (!e.isTrusted || !swallowEl) return;
    if (performance.now() > swallowUntil) { swallowEl = null; return; }
    if (e.target instanceof Node && swallowEl.contains(e.target)) {
      e.stopImmediatePropagation();
      e.preventDefault();
    }
    swallowEl = null;
  }, true);
})();
