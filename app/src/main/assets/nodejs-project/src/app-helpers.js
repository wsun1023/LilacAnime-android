// Pure formatting, SVG icon, image, and episode helpers extracted from app.js.
// Loaded right before app.js so all classic scripts share the same global helpers.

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
async function setImageSource(element,url){if(!element||!url)return;const resolved=await displayImage(url);if(element.isConnected)element.src=resolved}
function normalize(a) { return { provider:a.provider,id:a.id,mal_id:a.mal_id,title:a.title,title_english:a.title_english,title_japanese:a.title_japanese,images:a.images,score:a.score,year:a.year,type:a.type,episodes:a.episodes,status:a.status,synopsis:a.synopsis,genres:a.genres,season:a.season,aired:a.aired,availableEpisodes:a.availableEpisodes,totalEpisodes:a.totalEpisodes,updatedAt:a.updatedAt,studios:a.studios,trailer:a.trailer,url:a.url,canWatch:a.canWatch,subbed:a.subbed,dubbed:a.dubbed,anilistId:a.anilistId||null,malId:a.malId||null,seriesTagIds:a.seriesTagIds||[] }; }

function playLabel(text){return `<svg class="play-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M7 4.5v15l12.5-7.5Z"/></svg><span>${escapeHtml(text)}</span>`}
function heartIcon(){return '<svg class="library-heart-icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M20.5 9c0 5-8.5 10-8.5 10S3.5 14 3.5 9A4.5 4.5 0 0 1 12 7a4.5 4.5 0 0 1 8.5 2Z"/></svg>'}
function downloadIcon(type='download'){const paths={download:'<path d="M12 3v11m0 0 4-4m-4 4-4-4M5 19h14"/>',offline:'<path d="M12 4v9m0 0 3.5-3.5M12 13 8.5 9.5M6.5 19h11a3.5 3.5 0 0 0 .4-7A6 6 0 0 0 6.4 10.5 4.25 4.25 0 0 0 6.5 19Z"/>',close:'<path d="m7 7 10 10M17 7 7 17"/>',delete:'<path d="M5 7h14M9 7V4h6v3m-8 0 1 13h8l1-13M10 11v5m4-5v5"/>',play:'<path d="m8 5 11 7-11 7Z"/>',retry:'<path d="M5 8V4m0 4h4M6 7a7 7 0 1 1-1 8"/>'};return `<svg class="download-icon" viewBox="0 0 24 24" aria-hidden="true">${paths[type]||paths.download}</svg>`}
function updateLibraryButton(button,isSaved,withLabel=true){if(!button)return;button.classList.toggle('saved',isSaved);button.innerHTML=`${heartIcon()}${withLabel?'<span>내 목록</span>':''}`;button.setAttribute('aria-label',isSaved?'내 목록에서 삭제':'내 목록에 추가')}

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
