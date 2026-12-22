//! Recover blocked subreddit wiki pages and sidebars from Reddit's logged-out
//! web pages when the JSON API answers with an HTML 403.
use crate::utils::{format_url, rewrite_urls};
use cached::proc_macro::cached;
use scraper::{ElementRef, Html, Selector};
use std::borrow::Cow;
use std::sync::LazyLock;

static WIKI_BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.md.wiki").unwrap());
static HEADER: LazyLock<Selector> = LazyLock::new(|| Selector::parse("shreddit-subreddit-header[description]").unwrap());
static WIDGET: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.px-md.text-neutral-content-weak").unwrap());
static HEADING: LazyLock<Selector> = LazyLock::new(|| Selector::parse("h2").unwrap());
static RULE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("details").unwrap());
static RULE_TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("summary h2").unwrap());
static MD: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.md").unwrap());
static LINK: LazyLock<Selector> = LazyLock::new(|| Selector::parse("a[href]").unwrap());
static LABEL: LazyLock<Selector> = LazyLock::new(|| Selector::parse(".i18n-translatable-text").unwrap());

/// Widgets that only make sense on reddit.com itself.
const SKIPPED_WIDGETS: [&str; 2] = ["Installed Apps", "Moderators"];

/// Whether a JSON API error is the HTML 403 these fallbacks recover from.
pub fn blocked(msg: &str) -> bool {
	msg.starts_with("Reddit blocked this request (403 Forbidden)")
}

/// Fetch a wiki page's rendered HTML from the logged-out web page.
#[cached(size = 32, time = 60, result = true)]
pub async fn wiki(sub: String, page: String) -> Result<String, String> {
	let page = page.trim_matches('/');
	let path = if page.is_empty() { format!("/r/{sub}/wiki/") } else { format!("/r/{sub}/wiki/{page}/") };
	let html = crate::web::subreddit_page(path.clone()).await.map_err(|e| {
		log::warn!("Web wiki fallback failed for {path}: {e}");
		format!("Reddit blocked this wiki page, and the web fallback failed: {e}")
	})?;
	let wiki = wiki_html(&html).ok_or_else(|| {
		log::warn!("Web wiki fallback found no wiki content for {path} ({} bytes)", html.len());
		"Wiki page not found".to_string()
	})?;
	log::info!("Web wiki fallback for {path}: {} bytes", wiki.len());
	Ok(wiki)
}

/// Rebuild a subreddit sidebar from the widgets on its logged-out about page.
#[cached(size = 32, time = 60, result = true)]
pub async fn sidebar(sub: String) -> Result<String, String> {
	let path = format!("/r/{sub}/about/");
	let html = crate::web::subreddit_page(path.clone()).await.map_err(|e| {
		log::warn!("Web sidebar fallback failed for {path}: {e}");
		format!("Reddit blocked this sidebar, and the web fallback failed: {e}")
	})?;
	let sidebar = sidebar_html(&html).ok_or_else(|| {
		log::warn!("Web sidebar fallback found no sidebar for {path} ({} bytes)", html.len());
		"Reddit returned no sidebar for this subreddit".to_string()
	})?;
	log::info!("Web sidebar fallback for {path}: {} bytes", sidebar.len());
	Ok(sidebar)
}

/// Extract the wiki body, equivalent to the API's `content_html`.
fn wiki_html(html: &str) -> Option<String> {
	let document = Html::parse_document(html);
	let wiki = document.select(&WIKI_BODY).next()?;
	Some(rewrite_urls(&format!("<div class=\"md wiki\">{}</div>", sanitize(&wiki.inner_html()))))
}

/// Build sidebar HTML from the about page's description, text, rule and link widgets.
fn sidebar_html(html: &str) -> Option<String> {
	let document = Html::parse_document(html);
	let mut out = String::new();
	if let Some(description) = document.select(&HEADER).next().and_then(|h| h.value().attr("description")) {
		let description = collapse(description);
		if !description.is_empty() {
			out.push_str(&format!("<p>{}</p>", escape(&description)));
		}
	}
	for widget in document.select(&WIDGET) {
		let Some(title) = widget.select(&HEADING).next().map(text) else {
			continue;
		};
		if SKIPPED_WIDGETS.iter().any(|skip| title.eq_ignore_ascii_case(skip)) {
			continue;
		}
		let body = widget_body(widget);
		if !body.is_empty() {
			out.push_str(&format!("<h2>{}</h2>{body}", escape(&title)));
		}
	}
	(!out.is_empty()).then(|| rewrite_urls(&format!("<div class=\"md\">{out}</div>")))
}

fn widget_body(widget: ElementRef<'_>) -> String {
	let rules: Vec<String> = widget
		.select(&RULE)
		.filter_map(|rule| {
			let title = rule.select(&RULE_TITLE).next().map(text).filter(|t| !t.is_empty())?;
			let description = rule.select(&MD).next().map(|md| sanitize(&md.inner_html())).unwrap_or_default();
			Some(format!("<li><p><strong>{}</strong></p>{description}</li>", escape(&title)))
		})
		.collect();
	if !rules.is_empty() {
		return format!("<ol>{}</ol>", rules.concat());
	}
	if let Some(md) = widget.select(&MD).next() {
		return sanitize(&md.inner_html());
	}
	let mut seen = std::collections::HashSet::new();
	let links: Vec<String> = widget
		.select(&LINK)
		.filter_map(|link| {
			let href = format_url(link.value().attr("href")?);
			if !(href.starts_with("https://") || href.starts_with("http://") || (href.starts_with('/') && !href.starts_with("//"))) {
				return None;
			}
			let label = link.select(&LABEL).next().map_or_else(|| text(link), text);
			(!label.is_empty() && seen.insert((href.clone(), label.clone()))).then(|| format!("<li><a href=\"{}\">{}</a></li>", escape(&href), escape(&label)))
		})
		.collect();
	if links.is_empty() {
		String::new()
	} else {
		format!("<ul>{}</ul>", links.concat())
	}
}

/// Sanitize scraped Markdown HTML, proxying media and keeping wiki anchors.
fn sanitize(html: &str) -> String {
	let mut builder = ammonia::Builder::default();
	builder.link_rel(None);
	for heading in ["h1", "h2", "h3", "h4", "h5", "h6"] {
		builder.add_tag_attributes(heading, &["id"]);
	}
	builder.attribute_filter(|tag, attribute, value| match (tag, attribute) {
		("a", "href") | ("img", "src") => {
			let rewritten = format_url(value);
			if tag == "img" && (!rewritten.starts_with('/') || rewritten.starts_with("//")) {
				return None;
			}
			Some(Cow::Owned(rewritten))
		}
		(_, "id") => value.starts_with("wiki_").then_some(Cow::Borrowed(value)),
		_ => Some(Cow::Borrowed(value)),
	});
	builder.clean(html).to_string()
}

fn text(element: ElementRef<'_>) -> String {
	collapse(&element.text().collect::<String>())
}

fn collapse(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape(text: &str) -> String {
	text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn extracts_and_sanitizes_wiki_content() {
		let html = r#"<html><body><div class="wiki-content">
			<!-- SC_OFF --><html><head></head><body><div class="md wiki"><h2 id="wiki_social">Social</h2>
			<h3 id="sneaky">x</h3>
			<p><a href="https://www.reddit.com/r/buddycrossing/" rel="nofollow">/r/buddycrossing</a></p>
			<div class="table-container"><table><tr><td>cell</td></tr></table></div>
			<script>alert(1)</script><img src="https://tracker.example/x.png"><p onclick="x()">text</p>
			</div><!-- SC_ON --></body></html> <script src="https://embed.reddit.com/widgets.js"></script>
			</div></body></html>"#;
		let wiki = wiki_html(html).unwrap();
		assert!(wiki.starts_with("<div class=\"md wiki\">"), "{wiki}");
		assert!(wiki.contains(r#"<h2 id="wiki_social">Social</h2>"#), "{wiki}");
		assert!(wiki.contains("<h3>x</h3>"), "{wiki}");
		assert!(wiki.contains(r#"href="/r/buddycrossing/""#), "{wiki}");
		assert!(wiki.contains("<td>cell</td>"), "{wiki}");
		for bad in ["script", "alert", "tracker.example", "onclick", "widgets.js"] {
			assert!(!wiki.contains(bad), "{bad} in {wiki}");
		}
	}

	#[test]
	fn missing_wiki_pages_have_no_content() {
		assert_eq!(wiki_html(r#"<html><body><p>r/rust "index" does not exist</p></body></html>"#), None);
	}

	#[test]
	fn rebuilds_sidebar_from_about_widgets() {
		let html = r#"<html><body>
		<shreddit-subreddit-header name="test" description="A  place &amp; more"></shreddit-subreddit-header>
		<div class="px-md text-neutral-content-weak">
			<div><h2 class="uppercase"><div class="i18n-translatable-text">Community Bookmarks</div></h2></div>
			<div><a href="https://www.reddit.com/r/test/wiki/index/"><span class="group-hover:hidden i18n-translatable-text">Wiki</span><span class="hidden i18n-translatable-text">Wiki</span><faceplate-screen-reader-content>Wiki</faceplate-screen-reader-content></a>
			<a href="https://www.reddit.com/r/test/wiki/index/"><div class="i18n-translatable-text">Wiki</div></a>
			<a href="javascript:alert(1)"><div class="i18n-translatable-text">Bad</div></a></div>
		</div>
		<div class="px-md text-neutral-content-weak">
			<div><h2><div class="i18n-translatable-text">r/test Rules</div></h2></div>
			<details><summary><h2 class="i18n-translatable-text"> Be nice </h2></summary>
				<div id="-post-rtjson-content" class="md px-md"><p>Really <a href="/r/test/w/rules">nice</a>.</p></div></details>
			<details><summary><h2 class="i18n-translatable-text">No spam</h2></summary></details>
		</div>
		<div class="px-md text-neutral-content-weak">
			<div><h2><div class="i18n-translatable-text">Welcome &lt;friends&gt;</div></h2></div>
			<div><!-- SC_OFF --><div class="md"><p><strong>Featured</strong> posts</p><script>x</script></div><!-- SC_ON --></div>
		</div>
		<div class="px-md text-neutral-content-weak">
			<div><h2><div class="i18n-translatable-text">Installed Apps</div></h2></div>
			<a href="/apps/x"><div class="i18n-translatable-text">Some app</div></a>
		</div>
		<div class="px-md text-neutral-content-weak"><div><h2>Pic</h2></div><img src="https://styles.redditmedia.com/x.png"></div>
		</body></html>"#;
		let sidebar = sidebar_html(html).unwrap();
		assert_eq!(
			sidebar,
			concat!(
				r#"<div class="md"><p>A place &amp; more</p>"#,
				r#"<h2>Community Bookmarks</h2><ul><li><a href="/r/test/wiki/index/">Wiki</a></li></ul>"#,
				r#"<h2>r/test Rules</h2><ol><li><p><strong>Be nice</strong></p><p>Really <a href="/r/test/w/rules">nice</a>.</p></li>"#,
				r#"<li><p><strong>No spam</strong></p></li></ol>"#,
				r#"<h2>Welcome &lt;friends&gt;</h2><p><strong>Featured</strong> posts</p></div>"#,
			)
		);
	}

	#[test]
	fn pages_without_widgets_have_no_sidebar() {
		assert_eq!(sidebar_html("<html><body><p>Community not found</p></body></html>"), None);
	}

	#[test]
	fn recognizes_blocked_json_errors() {
		assert!(blocked("Reddit blocked this request (403 Forbidden) | /r/x/about.json"));
		assert!(!blocked("quarantined"));
	}
}
