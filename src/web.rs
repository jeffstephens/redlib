//! Bounded, logged-out web requests for comment fragments. No API bearer or
//! caller cookies are forwarded to this separate in-memory session.
use crate::browser::CLIENT;
use cookie_store::CookieStore;
use std::io::Read;
use std::sync::{LazyLock, Mutex};
use tokio::sync::Semaphore;
use tokio::time::{timeout, Duration};
use url::Url;
use wreq::header;

const BASE: &str = "https://www.reddit.com";
const MAX_BODY: usize = 8 * 1024 * 1024;
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";
static COOKIES: LazyLock<Mutex<CookieStore>> = LazyLock::new(|| Mutex::new(CookieStore::default()));
static REQUESTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

fn fragment_url(path: &str) -> Result<Url, String> {
	if !path.starts_with('/') || path.starts_with("//") {
		return Err("Refusing non-fragment URL".into());
	}
	let url = Url::parse(&format!("{BASE}{path}")).map_err(|_| "Invalid comment fragment URL")?;
	if !allowed_url(&url) {
		return Err("Refusing non-fragment URL".into());
	}
	Ok(url)
}

fn allowed_url(url: &Url) -> bool {
	let path = url.path();
	let fragment = ["/svc/shreddit/comments/", "/svc/shreddit/more-comments/", "/svc/shreddit/community-more-posts/"]
		.iter()
		.any(|prefix| path.starts_with(prefix));
	url.scheme() == "https"
		&& url.host_str() == Some("www.reddit.com")
		&& url.port_or_known_default() == Some(443)
		&& url.username().is_empty()
		&& url.password().is_none()
		&& (fragment || search_path(path) || subreddit_page_path(path))
}

fn valid_sub(sub: &str) -> bool {
	!sub.is_empty() && sub.len() <= 21 && sub.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The site-wide or single-subreddit web search page.
fn search_path(path: &str) -> bool {
	let Some(sub) = path.strip_prefix("/r/").and_then(|rest| rest.strip_suffix("/search/")) else {
		return path == "/search/";
	};
	valid_sub(sub)
}

/// A subreddit's about page (sidebar widgets) or one of its wiki pages.
fn subreddit_page_path(path: &str) -> bool {
	let Some((sub, rest)) = path.strip_prefix("/r/").and_then(|rest| rest.split_once('/')) else {
		return false;
	};
	if !valid_sub(sub) {
		return false;
	}
	if rest == "about/" || rest == "wiki/" {
		return true;
	}
	rest.strip_prefix("wiki/").and_then(|page| page.strip_suffix('/')).is_some_and(|page| {
		page.len() <= 128
			&& page
				.split('/')
				.all(|segment| !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
	})
}

/// Fetch a logged-out web search page as a browser navigation.
pub async fn search_page(path: String) -> Result<String, String> {
	let url = fragment_url(&path)?;
	if !search_path(url.path()) {
		return Err("Refusing non-search URL".into());
	}
	navigate(url).await
}

/// Fetch a logged-out subreddit wiki or about page as a browser navigation.
pub async fn subreddit_page(path: String) -> Result<String, String> {
	let url = fragment_url(&path)?;
	if !subreddit_page_path(url.path()) {
		return Err("Refusing non-subreddit page URL".into());
	}
	navigate(url).await
}

async fn navigate(url: Url) -> Result<String, String> {
	let _permit = REQUESTS.acquire().await.map_err(|_| "Web transport stopped")?;
	let html = timeout(Duration::from_secs(20), fetch_as(url, None, true))
		.await
		.map_err(|_| "Reddit web request timed out")??;
	if html.contains("<title>Reddit - Prove your humanity</title>") || html.contains("namedItem(\"solution\")") {
		return Err("Reddit answered with a bot check".into());
	}
	Ok(html)
}

pub async fn shreddit_fragment(path: String, cursor: Option<String>) -> Result<String, String> {
	let url = fragment_url(&path)?;
	let _permit = REQUESTS.acquire().await.map_err(|_| "Comment transport stopped")?;
	for attempt in 0..2 {
		let result = timeout(Duration::from_secs(20), fetch(url.clone(), cursor.clone()))
			.await
			.map_err(|_| "Reddit comment request timed out")??;
		if !result.contains("<title>Reddit - Prove your humanity</title>") {
			if !result.contains("shreddit-comment") && !result.contains("faceplate-partial") && !result.contains("shreddit-feed-page-loading") {
				return Err("Reddit returned an unexpected comment response".into());
			}
			return Ok(result);
		}
		if attempt == 0 {
			*COOKIES.lock().map_err(|_| "Comment session lock failed")? = CookieStore::default();
		}
	}
	Err("Reddit challenged the logged-out comments session; try again later".into())
}

async fn fetch(url: Url, cursor: Option<String>) -> Result<String, String> {
	fetch_as(url, cursor, false).await
}

async fn fetch_as(mut url: Url, mut cursor: Option<String>, navigate: bool) -> Result<String, String> {
	for _ in 0..4 {
		let csrf = format!("{:032x}", fastrand::u128(..));
		let stored = COOKIES
			.lock()
			.map_err(|_| "Comment session lock failed")?
			.get_request_values(&url)
			.filter(|(name, _)| *name != "over18" && (cursor.is_none() || *name != "csrf_token"))
			.map(|(name, value)| format!("{name}={value}"))
			.collect::<Vec<_>>()
			.join("; ");
		let mut cookies = format!("over18=1; {stored}");
		let body = if let Some(cursor) = &cursor {
			cookies.push_str(&format!("; csrf_token={csrf}"));
			serde_urlencoded::to_string([("cursor", cursor.as_str()), ("csrf_token", csrf.as_str())]).map_err(|_| "Invalid comment cursor")?
		} else {
			String::new()
		};
		let (accept, dest, mode) = if navigate {
			("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8", "document", "navigate")
		} else {
			("text/vnd.reddit.partial+html, text/html;q=0.9", "empty", "cors")
		};
		let mut request = CLIENT
			.request(if cursor.is_some() { wreq::Method::POST } else { wreq::Method::GET }, url.as_str())
			.header(header::USER_AGENT, USER_AGENT)
			.header(header::ACCEPT, accept)
			.header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
			.header(header::ACCEPT_ENCODING, "gzip")
			.header(header::COOKIE, cookies)
			.header(header::REFERER, "https://www.reddit.com/")
			.header("Sec-Fetch-Dest", dest)
			.header("Sec-Fetch-Mode", mode)
			.header("Sec-Fetch-Site", "same-origin");
		if cursor.is_some() {
			request = request.header(header::ORIGIN, BASE).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
		}
		let request = request.body(body);
		let response = request.send().await.map_err(|error| format!("Couldn't fetch Reddit fragments: {error}"))?;
		let received = response
			.headers()
			.get_all(header::SET_COOKIE)
			.iter()
			.filter_map(|value| value.to_str().ok())
			.filter_map(|value| cookie::Cookie::parse(value.to_owned()).ok())
			.collect::<Vec<_>>();
		{
			let mut store = COOKIES.lock().map_err(|_| "Comment session lock failed")?;
			store.store_response_cookies(received.into_iter(), &url);
			if store.iter_any().count() > 128 {
				*store = CookieStore::default();
			}
		}
		let status = response.status();
		if status.is_redirection() {
			let location = response
				.headers()
				.get(header::LOCATION)
				.and_then(|value| value.to_str().ok())
				.ok_or("Missing Reddit redirect")?;
			url = url.join(location).map_err(|_| "Invalid Reddit redirect")?;
			if !allowed_url(&url) {
				return Err("Refusing redirect outside Reddit comment fragments".into());
			}
			if matches!(status.as_u16(), 301..=303) {
				cursor = None;
			}
			continue;
		}
		if status.as_u16() == 429 {
			return Err("Reddit is rate limiting comment requests; try again later".into());
		}
		if !status.is_success() {
			return Err(format!("Reddit returned {status} for a web request"));
		}
		let encoding = response
			.headers()
			.get(header::CONTENT_ENCODING)
			.and_then(|value| value.to_str().ok())
			.unwrap_or("identity")
			.to_owned();
		let mut data = crate::browser::body(response).await?;
		if encoding == "gzip" {
			let decoder = libflate::gzip::Decoder::new(data.as_slice()).map_err(|_| "Invalid compressed comment response")?;
			let mut decoded = Vec::new();
			decoder.take(MAX_BODY as u64 + 1).read_to_end(&mut decoded).map_err(|_| "Couldn't decompress comments")?;
			if decoded.len() > MAX_BODY {
				return Err("Reddit comment response is too large".into());
			}
			data = decoded;
		} else if encoding != "identity" {
			return Err("Unsupported comment response compression".into());
		}
		return String::from_utf8(data).map_err(|_| "Invalid text in Reddit comments".into());
	}
	Err("Too many Reddit comment redirects".into())
}

#[cfg(test)]
mod tests {
	use super::*;
	#[test]
	fn restricts_fragment_destinations_and_redirects() {
		for path in [
			"/api/v1/me",
			"https://evil.example/svc/shreddit/comments/x",
			"//evil.example/svc/shreddit/comments/x",
			"/svc/shreddit/comments/../../api",
			"/svc/shreddit/comments/%2e%2e/%2e%2e/api",
		] {
			assert!(fragment_url(path).is_err(), "{path}");
		}
		assert!(fragment_url("/svc/shreddit/comments/r/rust/t3_abc?sort=TOP").is_ok());
		assert!(fragment_url("/svc/shreddit/community-more-posts/new/?name=rust&sort=new").is_ok());
		assert!(fragment_url("/svc/shreddit/community-more-posts/../../api").is_err());
		assert!(!allowed_url(&Url::parse("https://evil.example/svc/shreddit/comments/x").unwrap()));
		assert!(!allowed_url(&Url::parse("http://www.reddit.com/svc/shreddit/comments/x").unwrap()));
		assert!(fragment_url("/search/?q=rust&type=posts").is_ok());
		assert!(fragment_url("/r/rust/search/?q=x&restrict_sr=1").is_ok());
		for path in ["/r/rust/search/../../api/v1/me", "/r/a/b/search/", "/r//search/", "/user/x/search/"] {
			assert!(fragment_url(path).is_err(), "{path}");
		}
		for path in ["/r/rust/about/", "/r/rust/wiki/", "/r/rust/wiki/index/", "/r/Fitness/wiki/faq/nutrition-101/"] {
			assert!(fragment_url(path).is_ok(), "{path}");
		}
		for path in [
			"/r/rust/about",
			"/r/rust/about/sidebar/",
			"/r/rust/wiki/index",
			"/r/rust/wiki//",
			"/r/rust/wiki/a//b/",
			"/r/rust/wiki/../../api/v1/me/",
			"/r/rust/wiki/%2e%2e/api/",
			"/r/rust/wiki/index.json/",
			"/r/a.b/wiki/index/",
		] {
			assert!(fragment_url(path).is_err(), "{path}");
		}
	}
}
