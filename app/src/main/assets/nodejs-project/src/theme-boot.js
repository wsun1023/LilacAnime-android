// Runs right after <body> opens, before the page paints: the saved (or system) theme, so a reload does not flash dark first.
(()=>{const t=localStorage.getItem('theme')||'system';if(t==='light'||(t==='system'&&matchMedia('(prefers-color-scheme: light)').matches))document.body.classList.add('light')})();
(()=>{if(localStorage.getItem('liquidGlass')!=='false')document.body.classList.add('glass')})();
