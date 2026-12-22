# About this fork

This fork builds on [evrial/redlib](https://github.com/evrial/redlib), preserving
its Hyper HTTP client and OAuth implementation. It carries a small workaround
for [upstream issue #591](https://github.com/redlib-org/redlib/issues/591): encode
the separator before `comments` in outbound subreddit thread requests. Credit
to BrunoNRS for reporting the workaround; see also upstream PR #592.

Queries and other routes are unchanged. Non-JSON HTTP 403 responses explicitly
report the block. This is a temporary workaround: Reddit can change its request
filtering, and other endpoints may still be blocked.

The TLS connector explicitly advertises HTTP/1.1 through ALPN for both OAuth
and API requests. Controlled Linux-client tests found this avoided a TLS-profile
block without changing request headers, disabling certificate verification, or
capping the maximum TLS version. As with the path workaround, Reddit may change
its filtering again. Actual image testing remains part of release validation.

## Blocked thread fallback

When Reddit returns a non-JSON 403 for a thread, the fork fetches post metadata
from `/by_id` and comments from Reddit's logged-out web fragments. The regular
JSON path remains preferred. The parser/crawler is adapted from
[upstream PR #599](https://github.com/redlib-org/redlib/pull/599), with a separate
Hyper-based web session, sanitized comment HTML, and proxied comment images.

The fallback preserves nested replies, sorting, comment permalinks/context,
search, and existing rendering/preferences. It loads at most 12 extra fragments
with concurrency two and a 25-second expansion budget; remaining replies retain
links. A shared in-memory cookie jar is separate from OAuth and caller cookies.
Requests have time and body limits, follow only same-origin comment-fragment
redirects, and stop on HTTP 429. Captcha responses get one fresh-session retry.

This costs more requests than the JSON endpoint. Large threads initially show
fewer comments, and author flair, awards, or some rich comment embeds may be
missing from the web representation. Frontend changes and further blocking can
break this fallback too. Rust 1.88 or newer is required for the cookie store.

## Container images

Public images are available from
[GHCR](https://github.com/jeffstephens/redlib/pkgs/container/redlib) for
`linux/arm64` and `linux/amd64`. Each successful main-branch build publishes a
unique `main-<timestamp>-<commit>-<run>-<attempt>` tag. Use the complete tagged
image reference and digest from the release workflow summary or package page;
there is no rolling `latest` tag for these builds.

For example, replace `IMAGE_REFERENCE` below with the published reference:

```sh
docker run -d --name redlib --restart unless-stopped \
  -p 127.0.0.1:8080:8080 IMAGE_REFERENCE
```

Open `http://localhost:8080`. See the main [README](README.md) for application
configuration. Choose access controls appropriate to your own installation.
Browser preferences are stored in cookies; the application has no database.

## Checks and maintenance

GitHub Actions checks formatting, Clippy, compiles the full test suite, and runs
offline tests before publishing images. The workflow explicitly lists live
Reddit tests excluded from this deterministic gate. Passing CI does not prove
Reddit access: check listings, several threads, comment permalinks, additional
replies, and proxied media after an upgrade. `/settings` checks only the process.

Keep the previous image reference for rollback. Deployments and upgrades are
managed by each operator; the image workflow only builds and publishes.

Review changes from evrial/redlib and redlib-org/redlib before incorporating
them, keep local patches small, and remove workarounds when equivalent fixes
land upstream. Dependency updates require review as well. Two existing warnings
under current Clippy were fixed by removing a deprecated `core::f64` import
and a redundant formatting borrow.

## Blocked new/rising feeds

When Reddit returns an HTML 403 for a single-subreddit `new` or `rising` JSON
listing, use its logged-out web feed fragments for post IDs and ordering, then
fetch the usual post metadata through individual `/by_id` requests. Batched
metadata requests are also blocked. Existing post rendering, media proxies,
filters and NSFW handling continue to use the normal API metadata.

This fallback is limited to 25 posts per page, two concurrent metadata lookups
across feed pages, and a 30-second metadata budget. Feed results are cached in
memory for 30 seconds with at most 32 entries; existing API metadata caching
also applies. The shared web transport retains its response limits, timeout,
anonymous cookie jar and same-origin redirect checks.

Forward pagination is supported. Use browser Back for previous pages; the web
endpoint does not expose reverse pagination. Combined feeds and `/r/all` or
`/r/popular` are not covered. Other sorts and JSON error responses keep their
existing handling. This workaround requires more upstream requests and may
still fail if Reddit blocks individual metadata lookups or web fragments.

## GraphQL comments and browser-compatible transport

Comments now use the Android `PostComments` persisted GraphQL operation,
adapted from [upstream PR #603](https://github.com/redlib-org/redlib/pull/603).
Sorting, focused context, top-level continuation and nested reply cursors retain
Redlib's normal rendering. Responses and metadata are cached for 30 seconds
with a 32-entry comment cache; requests have a 20-second timeout and an 8 MiB
response limit. Inline comment images must resolve through local media proxies.

GraphQL and web fragments use pinned wreq/wreq-util versions with Chrome TLS
emulation, verified certificates, and manual restricted redirects. Other JSON
and media requests retain the existing Hyper client. Linux isolates BoringSSL
symbols from the existing OpenSSL dependency; macOS uses its native TLS backend.

When new/rising web fragments are blocked, use `SubredditFeedElements` for IDs,
ordering and forward cursors, adapted from polak14's upstream-linked GraphQL
patch at `29f18352cf54be4ffe579f773552acd0c45cdd08`. Existing metadata lookups,
page/concurrency limits and combined-feed restrictions still apply.

Images are built on native AMD64 and ARM64 runners because the browser TLS
library includes native C/C++ code. Only after both builds succeed is the
sortable multi-architecture release tag published. Intermediate architecture
suffix tags are not release tags. Persisted operation hashes and browser
fingerprints remain external dependencies that Reddit may block or change.

Profile metadata uses the upstream-linked `UserProfileDetails` persisted
operation through the same verified browser transport. Names, karma, creation
time, avatars, descriptions and NSFW flags are converted to the existing API
shape, with 32 cached profiles for 30 seconds. Unavailable or malformed profile
responses retain the explicit unavailable notice and correctly addressed tabs.

## Experimental archived history

Set `REDLIB_ENABLE_ARCHIVES=on` to expose **Archived history** on profiles, or
visit `/user/<username>/archive`. Opening a profile or this landing page does
not contact archives. Submitting the form sends the username to the selected
Arctic Shift and/or PullPush API from the instance, without Reddit credentials.
This does not unlock private data: only previously indexed public snapshots
can be returned, and coverage, content, availability and capture dates vary.

Posts and comments are separate searches. Results label source and capture time;
conflicting snapshots are marked. Each provider contributes up to 25 records
per page. Paging overlaps timestamp boundaries and explicitly stops if an API
cannot progress without dropping tied records. Provider failures preserve
available results. There are no automatic retries; rate limits cause backoff.
Requests have a 15-second overall deadline, a 2 MiB response limit, and at most
two concurrent provider requests. Up to 64 successful pages are held in memory
for 60 seconds. There is no database, disk cache or archive media download.

Archived text is escaped plain text, bounded to 8 KiB per record. Community and
NSFW filters apply; unknown ratings require explicit inclusion and remain hidden
in SFW-only instances. Source exclusions are respected as returned by their APIs.
Operators may additionally set environment-only `REDLIB_ARCHIVE_EXCLUDED_USERS`
to a comma-separated username list; this list is not published in instance info.
Rosint's own exclusions are not a shared provider removal list. Removal links
on the archive page point to the original providers.

## Blocked wiki pages and sidebars

When Reddit returns an HTML 403 for a subreddit wiki page's JSON, fetch the
logged-out `/r/<sub>/wiki/<page>/` web page through the browser transport and
use its `md wiki` block, which carries the same rendered HTML as the API's
`content_html`. When `about.json` is blocked for `/r/<sub>/about/sidebar`, the
sidebar is rebuilt from the logged-out `/r/<sub>/about/` page: the community
description, text widgets, rules and bookmark links. This reflects the current
widget sidebar rather than the old-style `description_html`; image and app
widgets are omitted.

Scraped HTML is sanitized, keeps only `wiki_` heading anchors, rewrites Reddit
links locally and drops images that cannot be proxied. Results are cached for
60 seconds (32 entries each). Only canonical subreddit wiki and about paths are
fetched or followed through redirects, and bot-check pages are reported as
failures. Changes to Reddit's page markup can break either fallback.
