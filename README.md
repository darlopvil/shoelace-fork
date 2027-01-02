# <img src="static/img/shoelace.svg" alt="" height="36"> Shoelace

Reads [Threads](https://www.threads.com) without an account, without
JavaScript, and without Threads knowing who is reading.

This is a fork of [Shoelace](https://sr.ht/~nixgoat/shoelace) 0.2.2, by Lux
Aliaga, modified since December 2026.

## What it shows

| Page | Address |
| --- | --- |
| Profile, with its older posts | `/@user` |
| Its other tabs | `/@user/replies`, `/@user/media`, `/@user/reposts` |
| Post, with its conversation | `/t/<code>`, `/@user/post/<code>` |
| Search | `/search?q=words` |
| Topic or hashtag | `/search?q=topic&serp_type=tags` |
| RSS feed of a profile | `/rss/user` |

They are the addresses of Threads, except for the feeds, so changing the domain
of a link is enough. The search box takes usernames, links and words.

Threads hides some things from whoever has no account: private profiles, part
of the replies, all but the first results of a search, and the older posts of
every tab but the first one.

## Changes from the original

### New

- Search, hashtags and topics.
- Tabs for replies, media and reposts, and the older posts of a profile.
- Polls, link previews, reposts, posts shared from Instagram, and counters for
  replies, reposts, quotes and shares.
- Longer conversations, with the replies to each reply.
- Feeds with everything that a post has, that readers can find on their own.
- `/health`, which says if Threads is answering.
- An About page.

### Fixed

- Posts, bios and links could put scripts in a page.
- A single odd post took down a whole profile.
- Pictures and videos were loaded whole into memory, and their links stopped
  working after a restart.
- Links and mentions broke depending on what was next to them.
- Rate limits, network failures and pages that don't exist all gave the same
  error, with internal text.
- Invalid HTML, faint text, and pages that were hard to use with a keyboard, a
  screen reader or a small screen.

### Under the hood

- It reads the pages that Threads gives to a browser without an account,
  instead of its old API.
- A sidecar sends the requests with the headers and the connection of Firefox.
- Profiles, posts and searches are remembered for a few minutes. Each visitor
  has a limit, and there is another one for everyone together, so that Threads
  gets as few requests as possible.
- Security headers, `robots.txt`, and logs that don't say what was visited.
- It builds from this repository, without Nix or Redis, and the tests don't
  contact Threads.
- No built-in TLS. A reverse proxy takes care of it.

## Running it

With Docker:

```bash
git clone https://github.com/darlopvil/shoelace-fork
cd shoelace-fork
cp docker-compose.yml.example docker-compose.yml
mkdir data
cp contrib/shoelace.toml data/shoelace.toml
```

Set `base_url` in `data/shoelace.toml` to the address that visitors will use,
and start it:

```bash
docker compose up -d --build
```

It listens on `127.0.0.1:8080`. The first build takes some minutes, and the next
ones only compile what changed.

### Behind a reverse proxy

- Send the address of the visitor in `X-Real-IP` or `X-Forwarded-For`. Without
  it, everyone shares the same limit.
- Consider keeping `/rss/` for yourself. Readers ask again and again, and those
  requests can be most of what Threads sees. `rss=false` turns the feeds off.
- The logs of the proxy do say what was visited, unless you change them.

## Configuration

Everything is explained in [`contrib/shoelace.toml`](contrib/shoelace.toml).
The settings that matter most:

| Setting | What it does |
| --- | --- |
| `server.base_url` | Address of the instance |
| `endpoint.frontend`, `api`, `rss` | Which parts are available |
| `proxy.backend` | `none` makes visitors load media from Threads, which will know who they are |
| `cache.minutes` | How long to remember what Threads said |
| `limits.*` | How much each visitor can ask for, and all of them together. The local network has no limits |
| `threads.sidecar` | Address of the sidecar. It has to be set, and an empty one turns it off |
| `logging.log_ips`, `log_paths` | Both are off, so the logs don't say who visited what |

### The sidecar

Threads can tell a browser from another program by how it connects. The
[sidecar](sidecar/app.py) connects as Firefox does, with
[curl_cffi](https://github.com/lexiforest/curl_cffi). Everything that goes to
Threads goes through it, media included, and it only accepts addresses of
Threads.

Browser versions get old. To move to a newer one, change the version of
`curl_cffi` in [`sidecar/Dockerfile`](sidecar/Dockerfile), set `IMPERSONATE` in
the environment of the sidecar to one of its Firefox profiles, and set
`threads.user_agent` to a similar version.

## Monitoring

`/health` tells how the latest requests of real visitors went. It asks nothing
to Threads by itself, so it can be checked as often as needed:

```json
{
  "status": "ok",
  "reason": "",
  "profiles": { "status": "ok", "last_success": 12, "last_failure": null }
}
```

`older`, `posts`, `searches` and `media` have the same fields as `profiles`.
`older` is for the posts of a profile that come after its first page. When
something is `failing`, the answer is a 503 with the reason. A part that nobody
has used yet is `unknown`.

## API

The same data as the pages, in JSON:

- `/api/user/<user>`, and `/api/user/<user>?after=<next>` for the older posts
- `/api/user/<user>/<tab>`, where the tab is `replies`, `media` or `reposts`
- `/api/post/<code>`
- `/api/search?q=<words>`, with `&serp_type=tags` for a topic

## Development

```bash
cargo test
```

The tests use a pretend Threads, with samples in
[`spools/fixtures`](spools/fixtures). The part that talks to Threads is in
[`spools`](spools), a modified copy of the library of the same name.

## License

[GPL-3.0-or-later](LICENSE), the same as the original. `spools` is
[LGPL-3.0-or-later](spools/LICENSE).
