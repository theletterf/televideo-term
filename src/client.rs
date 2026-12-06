use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::time::{Duration, Instant};

const API_BASE_URL: &str =
    "https://www.rainews.it/atomatic/televideo-service/api/televideo/nazionale";
const IMAGE_BASE_URL: &str = "https://www.rainews.it/tlvd/images/nazionale";
const CACHE_TTL: Duration = Duration::from_secs(300);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TEXT_CACHE_ENTRIES: usize = 64;
const MAX_IMAGE_CACHE_ENTRIES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelevideoPage {
    pub page_number: u16,
    pub sub_page: u16,
    pub title: Option<String>,
    pub lines: Vec<String>,
    pub is_graphical_only: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PageIndex {
    pages: BTreeMap<u16, Vec<u16>>,
}

impl PageIndex {
    pub fn sub_page_count(&self, page: u16) -> Option<u16> {
        self.pages
            .get(&page)
            .and_then(|subs| u16::try_from(subs.len()).ok())
            .filter(|&len| len > 0)
    }

    pub fn next_page(&self, current: u16) -> Option<u16> {
        self.pages.range((current.saturating_add(1))..).next().map(|(&p, _)| p)
    }

    pub fn prev_page(&self, current: u16) -> Option<u16> {
        self.pages.range(..current).next_back().map(|(&p, _)| p)
    }
}

struct BoundedCache<K, V> {
    entries: HashMap<K, (V, Instant)>,
    max_entries: usize,
    ttl: Duration,
}

impl<K: Eq + Hash + Clone, V: Clone> BoundedCache<K, V> {
    fn new(max_entries: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            max_entries,
            ttl,
        }
    }

    fn get(&mut self, key: &K) -> Option<V> {
        let now = Instant::now();
        if let Some((val, inserted_at)) = self.entries.get(key) {
            if now.duration_since(*inserted_at) < self.ttl {
                return Some(val.clone());
            }
        }
        self.entries.remove(key);
        None
    }

    fn insert(&mut self, key: K, value: V) {
        let now = Instant::now();
        if self.entries.len() >= self.max_entries && !self.entries.contains_key(&key) {
            // Evict expired entries first.
            self.entries
                .retain(|_, (_, inserted_at)| now.duration_since(*inserted_at) < self.ttl);

            // If still at capacity, evict the oldest entry.
            if self.entries.len() >= self.max_entries {
                if let Some(oldest_key) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, (_, inserted_at))| *inserted_at)
                    .map(|(k, _)| k.clone())
                {
                    self.entries.remove(&oldest_key);
                }
            }
        }
        self.entries.insert(key, (value, now));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

#[derive(Deserialize)]
struct ApiPageResponse {
    status: String,
    #[serde(rename = "subPage")]
    sub_page: Option<ApiSubPage>,
}

#[derive(Deserialize)]
struct ApiSubPage {
    #[serde(rename = "imagePath")]
    image_path: Option<String>,
    title: Option<String>,
    body: Option<String>,
}

#[derive(Deserialize)]
struct ApiListResponse {
    status: String,
    instance: Option<ApiInstance>,
}

#[derive(Deserialize)]
struct ApiInstance {
    pages: Vec<ApiPageEntry>,
}

#[derive(Deserialize)]
struct ApiPageEntry {
    #[serde(rename = "pageNumber")]
    page_number: u16,
    #[serde(rename = "subPages")]
    sub_pages: Vec<u16>,
}

pub struct TelevideoClient {
    http: reqwest::blocking::Client,
    text_cache: BoundedCache<(u16, u16), TelevideoPage>,
    image_cache: BoundedCache<(u16, u16), image::DynamicImage>,
    index_cache: Option<(PageIndex, Instant)>,
    api_base_url: String,
    image_base_url: String,
}

impl TelevideoClient {
    pub fn new() -> Result<Self> {
        let http = reqwest::blocking::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("Failed to initialize HTTP client")?;

        Ok(Self {
            http,
            text_cache: BoundedCache::new(MAX_TEXT_CACHE_ENTRIES, CACHE_TTL),
            image_cache: BoundedCache::new(MAX_IMAGE_CACHE_ENTRIES, CACHE_TTL),
            index_cache: None,
            api_base_url: API_BASE_URL.to_string(),
            image_base_url: IMAGE_BASE_URL.to_string(),
        })
    }

    fn page_api_url(&self, page: u16, sub_page: u16) -> String {
        let api_sub_page = sub_page.saturating_sub(1);
        format!("{}/{}/{}", self.api_base_url, page, api_sub_page)
    }

    fn image_url(&self, page: u16, sub_page: u16) -> String {
        if sub_page > 1 {
            format!("{}/16_9_page-{}.{}.png", self.image_base_url, page, sub_page)
        } else {
            format!("{}/16_9_page-{}.png", self.image_base_url, page)
        }
    }

    pub fn fetch_index(&mut self) -> Result<PageIndex> {
        if let Some((ref idx, inserted_at)) = self.index_cache {
            if inserted_at.elapsed() < CACHE_TTL {
                return Ok(idx.clone());
            }
        }

        let url = format!("{}/list", self.api_base_url);
        let response = self
            .http
            .get(&url)
            .send()
            .context("Failed to fetch Televideo page index")?;

        if !response.status().is_success() {
            bail!("Failed to fetch page index (HTTP {})", response.status());
        }

        let body = response
            .text()
            .context("Failed to read page index response")?;
        let index = parse_index_json(&body)?;
        self.index_cache = Some((index.clone(), Instant::now()));
        Ok(index)
    }

    pub fn fetch_page(&mut self, page: u16, sub_page: u16) -> Result<TelevideoPage> {
        let sub_page = sub_page.max(1);
        let cache_key = (page, sub_page);

        if let Some(cached) = self.text_cache.get(&cache_key) {
            return Ok(cached);
        }

        let url = self.page_api_url(page, sub_page);
        let response = self
            .http
            .get(&url)
            .send()
            .context("Failed to fetch page")?;

        if !response.status().is_success() {
            bail!("Page {}.{} not found", page, sub_page);
        }

        let json = response.text().context("Failed to read response")?;
        let televideo_page = parse_page_json(&json, page, sub_page)?;

        self.text_cache.insert(cache_key, televideo_page.clone());
        Ok(televideo_page)
    }

    pub fn fetch_image(&mut self, page: u16, sub_page: u16) -> Result<image::DynamicImage> {
        let sub_page = sub_page.max(1);
        let cache_key = (page, sub_page);

        if let Some(cached) = self.image_cache.get(&cache_key) {
            return Ok(cached);
        }

        let url = self.image_url(page, sub_page);
        let response = self
            .http
            .get(&url)
            .send()
            .context("Failed to fetch image")?;

        if !response.status().is_success() {
            bail!("Image for page {}.{} not found", page, sub_page);
        }

        let bytes = response
            .bytes()
            .context("Failed to read image response")?;

        let img = image::load_from_memory(&bytes).context("Failed to decode image")?;

        self.image_cache.insert(cache_key, img.clone());
        Ok(img)
    }

    pub fn clear_cache(&mut self) {
        self.text_cache.clear();
        self.image_cache.clear();
        self.index_cache = None;
    }
}

fn is_generic_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.starts_with("televideo ") && lower.contains("pagina ")
}

fn parse_page_json(json: &str, page: u16, sub_page: u16) -> Result<TelevideoPage> {
    let parsed: ApiPageResponse =
        serde_json::from_str(json).context("Failed to parse Televideo API response")?;

    if parsed.status != "OK" {
        bail!("Page {}.{} not available (status: {})", page, sub_page, parsed.status);
    }

    let api_sub = parsed
        .sub_page
        .ok_or_else(|| anyhow::anyhow!("Page {}.{} not found", page, sub_page))?;

    // Missing pages/subpages return a fallback banner URL instead of a /tlvd/images/ path.
    let valid_page = api_sub
        .image_path
        .as_deref()
        .is_some_and(|p| p.starts_with("/tlvd/images/"));

    if !valid_page {
        bail!("Page {}.{} not found", page, sub_page);
    }

    let title = api_sub
        .title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && !is_generic_title(t));

    let mut lines: Vec<String> = api_sub
        .body
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim_end().to_string())
        .collect();

    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }

    let is_graphical_only = lines.is_empty() && title.is_none();

    Ok(TelevideoPage {
        page_number: page,
        sub_page,
        title,
        lines,
        is_graphical_only,
    })
}

fn parse_index_json(json: &str) -> Result<PageIndex> {
    let parsed: ApiListResponse =
        serde_json::from_str(json).context("Failed to parse Televideo index response")?;

    if parsed.status != "OK" {
        bail!("Index unavailable (status: {})", parsed.status);
    }

    let instance = parsed
        .instance
        .ok_or_else(|| anyhow::anyhow!("Missing instance data in Televideo index"))?;

    let mut pages = BTreeMap::new();
    for entry in instance.pages {
        if !entry.sub_pages.is_empty() {
            let one_indexed: Vec<u16> = entry
                .sub_pages
                .into_iter()
                .map(|s| s.saturating_add(1))
                .collect();
            pages.insert(entry.page_number, one_indexed);
        }
    }

    Ok(PageIndex { pages })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_api_and_image_urls() {
        let client = TelevideoClient::new().unwrap();
        assert_eq!(
            client.page_api_url(100, 1),
            "https://www.rainews.it/atomatic/televideo-service/api/televideo/nazionale/100/0"
        );
        assert_eq!(
            client.page_api_url(100, 2),
            "https://www.rainews.it/atomatic/televideo-service/api/televideo/nazionale/100/1"
        );
        assert_eq!(
            client.image_url(100, 1),
            "https://www.rainews.it/tlvd/images/nazionale/16_9_page-100.png"
        );
        assert_eq!(
            client.image_url(100, 2),
            "https://www.rainews.it/tlvd/images/nazionale/16_9_page-100.2.png"
        );
    }

    #[test]
    fn parses_article_page_with_headline_and_body() {
        let sample = r#"{
            "status": "OK",
            "code": 200,
            "subPage": {
                "instance": "nazionale",
                "pageNumber": 101,
                "subPage": 0,
                "imagePath": "/tlvd/images/nazionale/16_9_page-101.png",
                "title": "Titolo di prova",
                "body": "Prima riga.\nSeconda riga con àèìòù.\n"
            }
        }"#;

        let page = parse_page_json(sample, 101, 1).unwrap();
        assert_eq!(page.page_number, 101);
        assert_eq!(page.sub_page, 1);
        assert_eq!(page.title.as_deref(), Some("Titolo di prova"));
        assert_eq!(page.lines, vec!["Prima riga.", "Seconda riga con àèìòù."]);
        assert!(!page.is_graphical_only);
    }

    #[test]
    fn ignores_generic_placeholder_title() {
        let sample = r#"{
            "status": "OK",
            "code": 200,
            "subPage": {
                "instance": "nazionale",
                "pageNumber": 102,
                "subPage": 0,
                "imagePath": "/tlvd/images/nazionale/16_9_page-102.png",
                "title": "televideo nazionale pagina 102 sottopagina 1",
                "body": "Notizia 1\nNotizia 2"
            }
        }"#;

        let page = parse_page_json(sample, 102, 1).unwrap();
        assert_eq!(page.title, None);
        assert_eq!(page.lines, vec!["Notizia 1", "Notizia 2"]);
        assert!(!page.is_graphical_only);
    }

    #[test]
    fn marks_graphical_page_without_body() {
        let sample = r#"{
            "status": "OK",
            "code": 200,
            "subPage": {
                "instance": "nazionale",
                "pageNumber": 100,
                "subPage": 0,
                "imagePath": "/tlvd/images/nazionale/16_9_page-100.png",
                "title": "televideo nazionale pagina 100 sottopagina 1"
            }
        }"#;

        let page = parse_page_json(sample, 100, 1).unwrap();
        assert!(page.is_graphical_only);
        assert!(page.lines.is_empty());
        assert_eq!(page.title, None);
    }

    #[test]
    fn rejects_fallback_banner_as_missing_page() {
        let sample = r#"{
            "status": "OK",
            "code": 200,
            "subPage": {
                "instance": "nazionale",
                "pageNumber": 105,
                "subPage": 0,
                "imagePath": "https://www.servizitelevideo.rai.it/cms2008/Contents/immagini/2023/3/Banner.png",
                "title": "televideo nazionale pagina 105 sottopagina 0"
            }
        }"#;

        let err = parse_page_json(sample, 105, 1).unwrap_err();
        assert!(err.to_string().contains("not found"));
    }

    #[test]
    fn parses_page_index_and_navigates() {
        let sample = r#"{
            "status": "OK",
            "code": 200,
            "instance": {
                "name": "nazionale",
                "label": "Nazionale",
                "pages": [
                    {"pageNumber": 100, "subPages": [0, 1, 2]},
                    {"pageNumber": 101, "subPages": [0]},
                    {"pageNumber": 103, "subPages": [0, 1]}
                ]
            }
        }"#;

        let index = parse_index_json(sample).unwrap();
        assert_eq!(index.sub_page_count(100), Some(3));
        assert_eq!(index.sub_page_count(101), Some(1));
        assert_eq!(index.sub_page_count(102), None);
        assert_eq!(index.next_page(101), Some(103));
        assert_eq!(index.next_page(103), None);
        assert_eq!(index.prev_page(103), Some(101));
        assert_eq!(index.prev_page(100), None);
    }

    #[test]
    fn bounded_cache_evicts_oldest_and_respects_ttl() {
        let mut cache = BoundedCache::new(2, Duration::from_secs(60));
        cache.insert(1, "a");
        std::thread::sleep(Duration::from_millis(2));
        cache.insert(2, "b");
        std::thread::sleep(Duration::from_millis(2));
        cache.insert(3, "c");

        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.get(&2), Some("b"));
        assert_eq!(cache.get(&3), Some("c"));

        let mut short_cache = BoundedCache::new(4, Duration::from_millis(1));
        short_cache.insert(10, "x");
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(short_cache.get(&10), None);
    }
}
