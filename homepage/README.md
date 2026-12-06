# mdmanager homepage

A static site, organized like nah's `homepage/`. Edit `fragment.html` for the
layout, styles, and homepage copy. `build.py` renders the repository's `docs/*.md`
at `/docs/` and `CHANGELOG.md` at `/news/`; edit those sources to change their
content. Unreleased changelog entries stay out of the public site.

The build copies the bundled Space Mono fonts from `assets/` and reuses the
repository's hero artwork and demo clips. It reads the version from
`Cargo.toml`.

## Build and preview

From the repository root, with Python 3.11 or newer:

```sh
python3 -m venv homepage/.venv
homepage/.venv/bin/pip install -r homepage/requirements.txt
homepage/.venv/bin/python homepage/build.py
python3 -m http.server 8090 --bind 127.0.0.1 --directory homepage/dist
```

Open <http://127.0.0.1:8090>. Serve the generated `homepage/dist/` directory at the
root of `mdmanager.dev`, with directory indexes and `404.html` as the error page.
Rebuild after changing docs, the changelog, or site sources. Generated output is
ignored by Git. The site needs no application server; only the theme toggle, copy
button and demo tabs use JavaScript. Clipboard access requires HTTPS or localhost.

## Publish

The site runs on Cloudflare Pages, project `mdmanager`, production branch `main`,
with custom domain `mdmanager.dev`; `mdmanager.ai` redirects to it. For a release,
build from the exact released commit after its GitHub release succeeds. For a
website-only update, use its committed revision on `main`. Deploy from `homepage/` so Wrangler loads its D1
binding:

```sh
cd homepage
npx wrangler pages deploy dist --project-name mdmanager --branch main
```

Use the operator's Cloudflare credentials through Relic; credentials do not belong
in this repository. The generated `_headers` serves `/install` as plain text without
caching. The installer selects a GitHub release and verifies the archive checksum
before replacing the binary. GitHub releases and website deploys are separate.

Verify `/`, `/docs/`, `/news/`, `/demo/`, `/install`, and an unknown path (404) on
the immutable deployment URL and `https://mdmanager.dev`. Smoke-install into a
temporary `MDMANAGER_INSTALL_DIR` on Linux and macOS and check `--version`.

## Installer metrics

`wrangler.toml` binds the `/install` Pages Function to the
`mdmanager-install-metrics` D1 database. Before deploying a schema change, run
`npx wrangler d1 migrations apply mdmanager-install-metrics --remote` from
`homepage/` with the operator's Cloudflare credentials.

`installer_fetches` keeps successful GET totals by UTC day, without IP addresses,
user agents, cookies, or other identifiers. These are installer fetches, not
unique people or confirmed installs; repeats and automation can count. The
`metric_snapshots` row preserves the Cloudflare endpoint count available before
the tracker was deployed. To query the combined count:

```sql
SELECT
  (SELECT COALESCE(SUM(value), 0) FROM metric_snapshots
   WHERE source = 'cloudflare' AND metric = 'retained_installer_endpoint_requests') +
  (SELECT COALESCE(SUM(fetches), 0) FROM installer_fetches) AS installer_fetches;
```

Run the Function tests with `npm test` from `homepage/`.

## Release

CI checks formatting, Clippy, Rust tests, installer verification, and the website
build on Linux and macOS. The tag workflow repeats CI, builds and runs the version
check natively on all four release targets, and publishes archives and checksums
only when every build succeeds.

For the next release, update `Cargo.toml` and regenerate `Cargo.lock`, finalize the
Unreleased changelog section, then commit and push to `main`. Require that commit's
CI to pass before creating and pushing its `vX.Y.Z` tag. Never move a public release
tag. Wait for the Release workflow to succeed before deploying the website.

## Re-record the demo

`demo/` records the demo from a clean Docker installation with VHS. The fixture is a
fictional Personal library with three machine Profiles over Claude, Codex, Cursor and
Pi, and a `harbor` Project as Context backdrop. `scenes.sh` drives the TUI in tmux
through five scenes and logs where each starts and ends, with its title and caption;
`agent.sh` plays the coding-agent pane with a scripted transcript around real CLI
commands.

```sh
homepage/demo/record.sh
```

Both themes come from the same tape. `record.sh` cuts each recording at the logged
scene boundaries and publishes `assets/demo/SCENE.mp4` and `SCENE-light.mp4`, plus an
AV1 `.webm` of each clip where it is smaller than the MP4 at no lower SSIM, the
README's `assets/review.gif` with its caption burned in below the terminal, and
`demo/scenes.json`, from which the build renders one tab per scene with its title and
caption as page text. The site plays the selected clip matching its theme, as WebM
when the browser decodes AV1 and that clip has one; the README
GIF stays dark like the rest of the README. Building the image compiles mdmanager from
the checkout, so the recording always matches the source it ships with. Watch each clip
before committing: a scene's first frame must be readable, and its last frame should
loop back to it without a half-drawn screen.

## Refresh the screenshot

The README and social cards share `assets/context-mdmanager.png`. Capture it from
the current TUI and the demo fixture after changing document rendering or Context:

```sh
docker build --network host -t mdmanager-demo -f homepage/demo/Dockerfile .
mkdir -p homepage/demo/out
docker run --rm --network none -v "$PWD/homepage/demo/out:/out" \
  -v "$PWD/homepage/demo/context.tape:/demo/context.tape:ro" \
  mdmanager-demo /demo/context.tape
cp homepage/demo/out/context-rendered.png assets/context-mdmanager.png
```

Review the PNG before committing and deploying. When replacing a social-card
image, change its filename and both references in `README.md` and `build.py` so
image caches receive a new URL.
