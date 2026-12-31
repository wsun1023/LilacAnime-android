// Evaluated in a fresh hidden WebView. Use only standard media and caption
// properties exposed by the page, never the site's private player state.
async ({hash, number, captionsOnly, id}) => {
  if (location.origin !== 'https://moeni.net' || location.pathname.replace(/\/$/, '') !== '/' + id) return null;
  const links = new Map();
  for (const a of document.querySelectorAll('.playlist a[href*="#"],[id$="-tabpane-ep"] a[href*="#"],.list-group-item a[href^="#"]')) {
    if (a.hash && !links.has(a.hash)) links.set(a.hash, a);
  }
  if (!links.size) return null;
  const fallback = /^#lilac-episode-(\d+)$/.exec(hash || '');
  if (fallback) number = Number(fallback[1]);
  if (!hash || fallback) {
    const matches = [...links.keys()].filter(key => {
      let title;
      try { title = decodeURIComponent(key.slice(1)).replace(/-/g,' ').trim(); }
      catch { return false; }
      if (/(?:더빙|특별편|OVA|OAD|SP\d*|극장판)/i.test(title)) return false;
      const m = title.match(/(?:^|\s)(?:제\s*|ep\.?\s*)?(\d+)\s*(?:화|회)?(?:\s*\(완\))?$/i);
      return m && Number(m[1]) === number;
    });
    if (matches.length !== 1) return {missing:true};
    hash = matches[0];
  }
  const link = links.get(hash);
  if (!link) return {missing:true};
  const mute = () => document.querySelectorAll('video').forEach(v => { v.muted = true; });
  new MutationObserver(mute).observe(document.body,{childList:true,subtree:true});
  mute();
  await new Promise(resolve => setTimeout(resolve, 3500));
  link.click();
  let direct = '', ticks = 0;
  for (let i = 0; i < 32; i++) {
    await new Promise(resolve => setTimeout(resolve, 250));
    const video = document.querySelector('#player video');
    if (!video) continue;
    video.muted = true;
    if (!captionsOnly && video.currentSrc) {
      if (!/^https:\/\/[^?#]+\.(?:mp4|m3u8)(?:[?#]|$)/i.test(video.currentSrc)) return {webOnly:true};
      direct = video.currentSrc;
    }
    for (const track of Array.from(video.textTracks || [])) {
      if (!['subtitles','captions'].includes(track.kind)) continue;
      if (track.language && !/^(ko|kor|und)(-|$)/i.test(track.language)) continue;
      if (track.mode === 'disabled') track.mode = 'hidden';
      if (!track.cues?.length || track.cues.length > 10000) continue;
      const cues = Array.from(track.cues,c => [c.startTime,c.endTime,c.text]);
      if (!cues.some(c => /[가-힣]/.test(c[2]))) continue;
      if ((direct || captionsOnly) && JSON.stringify(cues).length <= 1000000) return {direct,cues};
    }
    if (direct && ++ticks >= 6) break;
  }
  return {direct};
}
