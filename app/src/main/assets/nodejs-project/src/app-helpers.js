// Pure formatting, SVG icon, image, and episode helpers extracted from app.js.
// Loaded right before app.js so all classic scripts share the same global helpers.

// hls.js (window.Hls), run only when needed: index.html preloads it without running it (its <link id="hlsScript"> has the
// versioned address), and it is run once the page is idle after starting, or sooner when a video needs it.
let hlsLoading=null;
function loadHls(){
  if(window.Hls)return Promise.resolve(window.Hls);
  hlsLoading ||= new Promise((resolve,reject)=>{
    const script=document.createElement('script');script.src=document.querySelector('#hlsScript')?.href||'vendor/hls.min.js';
    script.onload=()=>window.Hls?resolve(window.Hls):reject(new Error('hls.js를 불러오지 못했습니다.'));
    script.onerror=()=>{hlsLoading=null;script.remove();reject(new Error('hls.js를 불러오지 못했습니다.'))};
    document.head.append(script);
  });
  return hlsLoading;
}
window.addEventListener('load',()=>{const run=()=>loadHls().catch(()=>{});if(window.requestIdleCallback)requestIdleCallback(run,{timeout:2000});else setTimeout(run,300)},{once:true});

// Quotes too: the result also goes inside attributes (data-title-for="…", src="…"), where a " would end the value.
function escapeHtml(v=''){const d=document.createElement('div');d.textContent=v;return d.innerHTML.replace(/"/g,'&quot;').replace(/'/g,'&#39;');}

function formatTime(value){if(!Number.isFinite(value))return '00:00';const seconds=Math.max(0,Math.floor(value)),h=Math.floor(seconds/3600),m=Math.floor(seconds%3600/60),s=seconds%60;return h?`${h}:${String(m).padStart(2,'0')}:${String(s).padStart(2,'0')}`:`${String(m).padStart(2,'0')}:${String(s).padStart(2,'0')}`}

// An address inside style="background-image:url('…')": the characters that would end the url(), the attribute or the
// tag are percent-encoded (an address from a source's page is not ours to trust).
function cssUrl(value){return String(value||'').replace(/["'<>\\()\s]/g,c=>'%'+c.charCodeAt(0).toString(16).padStart(2,'0'))}
function imageOf(a) { return a.images?.webp?.large_image_url || a.images?.jpg?.large_image_url || ''; }
async function displayImage(url){if(!url)return '';try{return await window.lilac.coverData(url)}catch{return url}}
// The last picture asked for wins: one still loading does not replace a later one (the spotlight's banner).
async function setBackgroundImage(element,url){if(!element||!url)return;element.dataset.backgroundFor=url;const resolved=await displayImage(url);if(element.isConnected&&element.dataset.backgroundFor===url)element.style.backgroundImage=`url(${JSON.stringify(resolved)})`}
// A poster is asked for (coverData, a call to the app per picture) only when its card comes near the screen: a long
// list, a tab not shown and the far end of a rail wait. The pages scroll in <main>, not the document, so <main> is the
// root its margin (800px ahead) applies to; scrollMargin lets a rail's own scrolling count as near too (where the
// WebView knows it; elsewhere those posters come as the rail scrolls them into view). A card put anywhere else gets
// its poster at once.
const lazyRoot=document.querySelector('main');
const lazyBackgrounds=typeof IntersectionObserver==='function'&&lazyRoot?new IntersectionObserver(entries=>{for(const entry of entries){const target=entry.target;if(!entry.isIntersecting&&!(target.isConnected&&!lazyRoot.contains(target)))continue;lazyBackgrounds.unobserve(target);const url=target.dataset.lazyBackground;delete target.dataset.lazyBackground;setBackgroundImage(target,url)}},{root:lazyRoot,rootMargin:'800px 600px',scrollMargin:'600px'}):null;
function lazyBackgroundImage(element,url){if(!element||!url)return;if(!lazyBackgrounds){setBackgroundImage(element,url);return}element.dataset.lazyBackground=url;lazyBackgrounds.observe(element)}
// Cards rise in when they appear (motion.css). A list drawn again (a heart tapped, a sync, back from the player) keeps the
// cards it already showed still: those get .settled, found by key(card), and only cards new to it rise in.
function settleShown(container,cards,key){const shown=new Set([...container.children].map(key).filter(Boolean));for(const card of cards)if(shown.has(key(card)))card.classList.add('settled');return cards}
// A card that has risen in stays settled, so showing its tab again (a view going from display:none to shown restarts its
// CSS animations) fades the page in without every card rising again.
document.addEventListener('animationend',event=>{if(event.animationName==='motion-rise'&&event.target.matches?.('.anime-card,.continue-card,.history-card'))event.target.classList.add('settled')},true);
async function setImageSource(element,url){if(!element||!url)return;const resolved=await displayImage(url);if(element.isConnected)element.src=resolved}
function normalize(a) { return { provider:a.provider,id:a.id,mal_id:a.mal_id,title:a.title,title_english:a.title_english,title_japanese:a.title_japanese,images:a.images,score:a.score,year:a.year,type:a.type,episodes:a.episodes,status:a.status,synopsis:a.synopsis,genres:a.genres,season:a.season,aired:a.aired,availableEpisodes:a.availableEpisodes,totalEpisodes:a.totalEpisodes,updatedAt:a.updatedAt,studios:a.studios,trailer:a.trailer,url:a.url,canWatch:a.canWatch,subbed:a.subbed,dubbed:a.dubbed,anilistId:a.anilistId||null,malId:a.malId||null,seriesTagIds:a.seriesTagIds||[] }; }

function playLabel(text){return `<svg class="play-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M7 4.5v15l12.5-7.5Z"/></svg><span>${escapeHtml(text)}</span>`}
function heartIcon(){return '<svg class="library-heart-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M20.5 9c0 5-8.5 10-8.5 10S3.5 14 3.5 9A4.5 4.5 0 0 1 12 7a4.5 4.5 0 0 1 8.5 2Z"/></svg>'}
function downloadIcon(type='download'){const paths={download:'<path d="M12 3v11m0 0 4-4m-4 4-4-4M5 19h14"/>',offline:'<path d="M12 4v9m0 0 3.5-3.5M12 13 8.5 9.5M6.5 19h11a3.5 3.5 0 0 0 .4-7A6 6 0 0 0 6.4 10.5 4.25 4.25 0 0 0 6.5 19Z"/>',close:'<path d="m7 7 10 10M17 7 7 17"/>',delete:'<path d="M5 7h14M9 7V4h6v3m-8 0 1 13h8l1-13M10 11v5m4-5v5"/>',play:'<path d="m8 5 11 7-11 7Z"/>',retry:'<path d="M5 8V4m0 4h4M6 7a7 7 0 1 1-1 8"/>'};return `<svg class="download-icon" viewBox="0 0 24 24" aria-hidden="true">${paths[type]||paths.download}</svg>`}
function updateLibraryButton(button,isSaved,withLabel=true){
  if(!button)return;
  button.classList.toggle('saved',isSaved);
  if(button.classList.contains('hero-bookmark')){
    button.setAttribute('aria-pressed',String(isSaved));
    button.setAttribute('aria-label',isSaved?'북마크 해제':'북마크 추가');
    button.querySelector('.bookmark-shape').setAttribute('d',isSaved?'M5.5 3.5h13v17l-6.5-4-6.5 4Z':'M14 3.5H5.5v17l6.5-4 6.5 4V10');
    return;
  }
  button.innerHTML=`${heartIcon()}${withLabel?'<span>찜</span>':''}`;button.setAttribute('aria-label',isSaved?'찜 목록에서 삭제':'찜 목록에 추가')}

function episodeRanges(numbers){const sorted=[...new Set(numbers.map(Number).filter(Number.isFinite))].sort((a,b)=>a-b),parts=[];for(let i=0;i<sorted.length;){let j=i;while(j+1<sorted.length&&sorted[j+1]===sorted[j]+1)j++;parts.push(j>i+1?`${sorted[i]}~${sorted[j]}`:j>i?`${sorted[i]}, ${sorted[j]}`:String(sorted[i]));i=j+1}return parts.join(', ')}
function episodeRef(episode){return encodeURIComponent(String(episode.url||episode.token||episode.id||episode.number||''))}
// Linkkf episodes saved before they carried a number (history, downloads) only have their name ("12", "12화").
function episodeNumberOf(episode){if(episode?.special)return null;return Number(episode?.number)||Number(String(episode?.name??'').match(/\d+/)?.[0])||null}
// How an episode is named: "12화", or a special's own label ("OVA 1화", "SP 노벨 히로인즈").
function episodeTitle(episode){const name=String(episode?.name||episode?.number||'');return /\d$/.test(name)?`${name}화`:name}
// A download's episode: its label when it is a special, else its number.
function jobEpisodeText(job){return job.episodeLabel||`${job.episodeNumber}화`}

function nearbyEpisodes(episodes,current){
  const others=(episodes||[]).filter(ep=>episodeRef(ep)!==episodeRef(current));
  const training=[1,2,3,4,5].map(number=>others.find(ep=>episodeNumberOf(ep)===number)).filter(Boolean);
  const fallback=others.slice().sort((a,b)=>Math.abs((episodeNumberOf(a)||0)-(episodeNumberOf(current)||0))-Math.abs((episodeNumberOf(b)||0)-(episodeNumberOf(current)||0)));
  return [...new Map([...training,...fallback].map(ep=>[episodeRef(ep),ep])).values()].slice(0,5);
}
