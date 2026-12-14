//! anime:for-you: 홈 "내 취향 맞춤 추천". The works AniList users recommend alongside the ones the user watched lately or
//! saved (the seeds, up to five, the first weighing most), less those already watched or saved. A work several seeds
//! lead to ranks above one only a single seed does.
//!
//! What AniList recommends for a work is kept a day per work (a work AniList does not know, six hours), in memory and
//! in for-you-cache.json; the ranking and the exclusions are worked out anew on each call. So watching something new
//! or saving a work asks AniList only about a seed it has not seen; `force` asks again for every seed. Adult works
//! (AniList's isAdult) are left out unless the request says `includeAdult` (설정 > AniList 추천에 성인물 표시).

use super::*;
use std::collections::HashSet;

const FOR_YOU_QUERY: &str = "query($id:Int,$mal:Int){Media(id:$id,idMal:$mal,type:ANIME){id recommendations(perPage:15,sort:[RATING_DESC]){nodes{rating mediaRecommendation{id idMal type format seasonYear episodes averageScore isAdult title{romaji english native} coverImage{large}}}}}}";
const CACHE_FILE: &str = "for-you-cache.json";
const FOUND_TTL_MS: f64 = DAY;
const MISSING_TTL_MS: f64 = 6.0 * 60.0 * 60000.0;
const MAX_SEEDS: usize = 5;
const MAX_ITEMS: usize = 15;
const MAX_CACHED: usize = 80;

/// A seed work (its place in the request) and what AniList recommends with it.
struct Seed {
    index: usize,
    title: String,
    weight: f64,
    anilist_id: f64,
    recommendations: Vec<Value>,
}

/// The works to leave out: watched or saved, by AniList id, MAL id or title, and adult ones unless they are wanted.
#[derive(Default)]
struct Exclude {
    anilist: HashSet<i64>,
    mal: HashSet<i64>,
    titles: HashSet<String>,
    include_adult: bool,
}

impl Exclude {
    fn from(value: Option<&Value>) -> Self {
        let numbers = |name: &str| -> HashSet<i64> {
            list(value.and_then(|v| v.get(name))).iter().map(|v| js_number(Some(v))).filter(|n| n.is_finite() && *n > 0.0).map(|n| n as i64).collect()
        };
        Exclude {
            anilist: numbers("anilistIds"),
            mal: numbers("malIds"),
            titles: list(value.and_then(|v| v.get("titles"))).iter().map(|v| compare_key_of(Some(v))).filter(|k| k.chars().count() >= 2).collect(),
            include_adult: false,
        }
    }

    fn hits(&self, item: &Value) -> bool {
        let id = |name: &str| js_number(item.get(name));
        let (anilist, mal) = (id("anilistId"), id("malId"));
        (!self.include_adult && item.get("adult").is_some_and(truthy))
            || (anilist.is_finite() && self.anilist.contains(&(anilist as i64)))
            || (mal.is_finite() && mal > 0.0 && self.mal.contains(&(mal as i64)))
            || ["title", "romaji", "title_japanese"].iter().any(|name| {
                let key = compare_key_of(item.get(*name));
                !key.is_empty() && self.titles.contains(&key)
            })
    }
}

pub(super) async fn call(app: &Arc<App>, request: Option<&Value>) -> Value {
    let empty = Map::new();
    let request = request.and_then(Value::as_object).unwrap_or(&empty);
    let seeds: Vec<Map<String, Value>> = list(request.get("seeds")).iter().filter_map(Value::as_object).take(MAX_SEEDS).cloned().collect();
    if seeds.is_empty() {
        return json!({ "items": [], "seeds": 0 });
    }
    let force = request.get("force").is_some_and(truthy);
    let exclude = Exclude { include_adult: request.get("includeAdult").is_some_and(truthy), ..Exclude::from(request.get("exclude")) };
    let lookups = futures_util::future::join_all(seeds.iter().map(|seed| seed_recommendations(app, seed, force))).await;
    let mut found = Vec::new();
    let mut failed = 0;
    for (index, (seed, lookup)) in seeds.iter().zip(lookups).enumerate() {
        match lookup {
            Ok(Some((anilist_id, recommendations))) => found.push(Seed { index, title: seed_title(seed), weight: 1.0 / (1.0 + 0.25 * index as f64), anilist_id, recommendations }),
            Ok(None) => {}
            Err(_) => failed += 1,
        }
    }
    json!({ "items": rank(&found, &exclude, MAX_ITEMS), "seeds": found.len(), "failed": failed })
}

/// The name a seed is shown by under a recommendation ("○○○ 기반"): the one the page gave, else its own.
fn seed_title(seed: &Map<String, Value>) -> String {
    ["seedTitle", "title", "title_english", "title_japanese"]
        .iter()
        .map(|name| js_trim(&field(seed, name)).to_string())
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// A seed's AniList id and recommendations: kept from an earlier call, else from its extras when its page was opened
/// lately, else a lookup of the recommendations alone. None when AniList has no entry for it.
async fn seed_recommendations(app: &Arc<App>, seed: &Map<String, Value>, force: bool) -> Result<Option<(f64, Vec<Value>)>, String> {
    let key = seed_key(seed);
    if !force {
        if let Some(kept) = cached(app, &key) {
            return Ok(kept);
        }
        if let Some(extras) = loaded_extras(app, seed) {
            let found = (js_number(extras.get("anilistId")), list(extras.get("recommendations")).to_vec());
            store(app, &key, Some(&found));
            return Ok(Some(found));
        }
    }
    let found = match anilist_variables(app, seed).await? {
        None => None,
        Some(variables) => {
            let data = anilist(app, FOR_YOU_QUERY, variables).await.map_err(|e| e.message)?;
            data.get("Media").filter(|m| truthy(m)).map(|media| {
                let own_id = js_number(media.get("id"));
                (own_id, recommended(media.get("recommendations"), own_id, &[]))
            })
        }
    };
    store(app, &key, found.as_ref());
    Ok(found)
}

/// The recommendations of all seeds as one list, best first: score = Σ(seed weight × ln(votes + 2)) + 2.5 for each
/// further seed it comes from + AniList's average score / 100. Each with its votes summed and the seeds it comes from
/// (two at most): their names in becauseOf, their places in the request in becauseOfSeeds.
fn rank(seeds: &[Seed], exclude: &Exclude, limit: usize) -> Vec<Value> {
    struct Pick {
        item: Value,
        weighted: f64,
        votes: f64,
        matches: usize,
        because: Vec<(usize, String)>,
    }
    let seed_ids: HashSet<i64> = seeds.iter().map(|s| s.anilist_id).filter(|n| n.is_finite()).map(|n| n as i64).collect();
    let mut picks: IndexMap<i64, Pick> = IndexMap::new();
    for seed in seeds {
        for item in &seed.recommendations {
            let id = js_number(item.get("anilistId"));
            let rating = js_number(item.get("rating"));
            if !id.is_finite() || !(rating > 0.0) || seed_ids.contains(&(id as i64)) || exclude.hits(item) {
                continue;
            }
            let pick = picks.entry(id as i64).or_insert_with(|| Pick { item: item.clone(), weighted: 0.0, votes: 0.0, matches: 0, because: Vec::new() });
            pick.weighted += seed.weight * (rating + 2.0).ln();
            pick.votes += rating;
            pick.matches += 1;
            if pick.because.len() < 2 && !pick.because.iter().any(|(index, _)| *index == seed.index) {
                pick.because.push((seed.index, seed.title.clone()));
            }
        }
    }
    let mut scored: Vec<(f64, Pick)> = picks
        .into_values()
        .map(|pick| {
            // The entry's score is AniList's averageScore / 10.
            let average = number_or_zero(pick.item.get("score")) * 10.0;
            (pick.weighted + (pick.matches as f64 - 1.0) * 2.5 + average / 100.0, pick)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.votes.total_cmp(&a.1.votes)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, pick)| {
            let mut item = pick.item;
            item["votes"] = json_number(pick.votes);
            item["matches"] = json!(pick.matches);
            item["becauseOf"] = json!(pick.because.iter().map(|(_, title)| title).filter(|t| !t.is_empty()).collect::<Vec<_>>());
            item["becauseOfSeeds"] = json!(pick.because.iter().map(|(index, _)| index).collect::<Vec<_>>());
            item
        })
        .collect()
}

/// A seed by its source and ids, else its name: the same work keeps its key from one call to the next.
fn seed_key(seed: &Map<String, Value>) -> String {
    let (anilist, mal) = ids(seed);
    format!("{}|{}|{}|{}", work_key(seed), anilist.unwrap_or(0.0), mal.unwrap_or(0.0), compare_key(&search_title(seed)))
}

fn with_cache<T>(app: &App, f: impl FnOnce(&mut Map<String, Value>) -> T) -> T {
    let mut slot = meta(app).for_you.lock();
    let data = slot.get_or_insert_with(|| read_cache(app, CACHE_FILE));
    f(data)
}

/// An entry still fresh: a day when AniList had the work, six hours when it did not.
fn fresh(entry: &Value, now: f64) -> bool {
    let ttl = if entry.get("anilistId").is_some_and(truthy) { FOUND_TTL_MS } else { MISSING_TTL_MS };
    now - js_number(entry.get("time")) < ttl
}

/// Some(None) for a work AniList did not have, when that is still fresh.
fn cached(app: &App, key: &str) -> Option<Option<(f64, Vec<Value>)>> {
    with_cache(app, |data| {
        let entry = data.get(key).filter(|entry| fresh(entry, now_ms()))?;
        let id = js_number(entry.get("anilistId"));
        Some((id.is_finite() && id > 0.0).then(|| (id, list(entry.get("recommendations")).to_vec())))
    })
}

/// Kept with the other fresh entries, the newest MAX_CACHED.
fn store(app: &App, key: &str, found: Option<&(f64, Vec<Value>)>) {
    let snapshot = with_cache(app, |data| {
        let now = now_ms();
        let entry = match found {
            Some((id, recommendations)) => json!({ "time": json_number(now), "anilistId": json_number(*id), "recommendations": recommendations }),
            None => json!({ "time": json_number(now), "anilistId": null, "recommendations": [] }),
        };
        data.insert(key.to_string(), entry);
        data.retain(|_, entry| fresh(entry, now));
        while data.len() > MAX_CACHED {
            let oldest = data.iter().min_by(|a, b| js_number(a.1.get("time")).total_cmp(&js_number(b.1.get("time")))).map(|(k, _)| k.clone());
            match oldest {
                Some(oldest) => data.remove(&oldest),
                None => break,
            };
        }
        data.clone()
    });
    write_cache(app, CACHE_FILE, &snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: i64, rating: f64, title: &str, score: f64) -> Value {
        json!({ "anilistId": id, "malId": id + 1000, "title": title, "romaji": title, "title_japanese": "", "rating": rating, "score": score })
    }

    fn seed(title: &str, index: usize, anilist_id: f64, recommendations: Vec<Value>) -> Seed {
        Seed { index, title: title.into(), weight: 1.0 / (1.0 + 0.25 * index as f64), anilist_id, recommendations }
    }

    #[test]
    fn shared_recommendations_rank_first() {
        let seeds = vec![
            seed("A", 0, 1.0, vec![rec(10, 300.0, "Popular", 8.0), rec(20, 40.0, "Shared", 7.5)]),
            seed("B", 1, 2.0, vec![rec(20, 35.0, "Shared", 7.5), rec(30, 5.0, "Small", 6.0)]),
        ];
        let items = rank(&seeds, &Exclude::default(), 15);
        let ids: Vec<i64> = items.iter().map(|i| i["anilistId"].as_i64().unwrap()).collect();
        assert_eq!(ids, vec![20, 10, 30]);
        assert_eq!(items[0]["votes"], 75);
        assert_eq!(items[0]["matches"], 2);
        assert_eq!(items[0]["becauseOf"], json!(["A", "B"]));
        assert_eq!(items[0]["becauseOfSeeds"], json!([0, 1]));
        assert_eq!(items[1]["becauseOf"], json!(["A"]));
        assert_eq!(items[2]["becauseOfSeeds"], json!([1]));
    }

    #[test]
    fn leaves_out_watched_seeds_and_unvoted() {
        let seeds = vec![
            seed("A", 0, 1.0, vec![rec(2, 90.0, "Seed B", 8.0), rec(10, 50.0, "Watched By Id", 8.0), rec(11, 50.0, "Saved: By Title!", 8.0), rec(12, 0.0, "No Votes", 9.0), rec(13, -3.0, "Downvoted", 9.0), rec(14, 1.0, "Kept", 5.0)]),
            seed("B", 1, 2.0, vec![rec(15, 4.0, "Mal Excluded", 6.0)]),
        ];
        let exclude = Exclude::from(Some(&json!({ "anilistIds": [10], "malIds": [1015], "titles": ["saved by title"] })));
        let items = rank(&seeds, &exclude, 15);
        let ids: Vec<i64> = items.iter().map(|i| i["anilistId"].as_i64().unwrap()).collect();
        assert_eq!(ids, vec![14]);
    }

    #[test]
    fn adult_only_when_wanted() {
        let mut adult = rec(40, 80.0, "Adult", 7.0);
        adult["adult"] = json!(true);
        let seeds = vec![seed("A", 0, 1.0, vec![adult, rec(41, 10.0, "General", 7.0)])];
        let ids = |exclude: &Exclude| rank(&seeds, exclude, 15).iter().map(|i| i["anilistId"].as_i64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ids(&Exclude::default()), vec![41]);
        assert_eq!(ids(&Exclude { include_adult: true, ..Exclude::default() }), vec![40, 41]);
    }

    #[test]
    fn limits_keys_and_freshness() {
        let many: Vec<Value> = (0..30).map(|i| rec(100 + i, 10.0 + i as f64, &format!("W{i}"), 7.0)).collect();
        assert_eq!(rank(&[seed("A", 0, 1.0, many)], &Exclude::default(), 15).len(), 15);
        let a = json!({ "provider": "reanime", "id": "x", "anilistId": 5, "title": "Frieren" }).as_object().unwrap().clone();
        let b = json!({ "provider": "reanime", "id": "y", "anilistId": 6, "title": "Frieren" }).as_object().unwrap().clone();
        let renamed = json!({ "provider": "reanime", "id": "x", "anilistId": 5, "title": "Frieren", "seedTitle": "장송의 프리렌" }).as_object().unwrap().clone();
        assert_eq!(seed_key(&a), seed_key(&renamed));
        assert_ne!(seed_key(&a), seed_key(&b));
        assert_eq!(seed_title(&renamed), "장송의 프리렌");
        let now = 1_000_000_000.0;
        assert!(fresh(&json!({ "time": now - 20.0 * 3_600_000.0, "anilistId": 5 }), now));
        assert!(!fresh(&json!({ "time": now - 20.0 * 3_600_000.0, "anilistId": null }), now));
        assert!(!fresh(&json!({ "time": now - 25.0 * 3_600_000.0, "anilistId": 5 }), now));
    }
}
