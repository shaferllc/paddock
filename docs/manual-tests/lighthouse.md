# Page speed (`/lighthouse`)

**Get data in:** open the page from the Paddock app (the URL carries the token), pick a site, press **Run audit**. Or `scripts/seed-lighthouse.sh` (needs a site called `demo-static`; `SITE=name` overrides).

**Expected for a plain static site with no extra headers:**
- A score ring (0-100; green >= 90, amber >= 50, red below) and tiles: TTFB (median of 3 fetches), HTML size, request count, bytes transferred, CSS/JS/image counts and sizes.
- Findings with their point cost, e.g. "No Content-Security-Policy" (-2), "No Referrer-Policy" (-1), "No X-Content-Type-Options" (-2), "Page can be framed by any site" (-2), "http is not redirected to https" (-8) when the site is not secured, "Missing meta description" (-3) / "Missing viewport meta" (-8) when absent. The score is 100 minus the sum of the points.
- The first run says "First run for this site"; run it again: the list shows two rows and the detail shows "Since the previous run" with score and TTFB deltas. Add a `<meta name="viewport" ...>` to the site and re-run: the viewport finding moves to Fixed and the score rises by 8.
- Only the last 20 runs per site are kept (`~/.paddock/state/lighthouse.json`, 0600).

**Full Lighthouse (optional):** with `lighthouse` on PATH (`npm i -g lighthouse`) and Chrome installed, "Run full Lighthouse" appears; click it: "Running headless Chrome" shows, then Performance / Accessibility / Best Practices / SEO scores (stopped at 90 s). Without it the button is hidden and the box says how to install it.

**Negative:**
- Open `/lighthouse` without the `#token`: history is visible, the buttons are disabled.
- `curl -s -X POST -d '{"site":"demo-static"}' http://127.0.0.1:9912/lighthouse/run` is 403 (no token).
- With the token, `{"site":"not-a-site"}` answers `{"ok":false,"error":"no site named ..."}`; `{"site":"demo-static","path":"//evil.test/"}` is rejected. Only registry sites are fetched, and only through the local proxy.

**Note:** the optional full Lighthouse run does not disable certificate checks. It relies on Paddock's local CA being trusted by the system (done by `paddock setup`); if Chrome reports a certificate error, re-run setup.

**Real staging/production sites:** see "Real staging and production sites" in `environments.md`. The Environment menu defaults to Local; a real target needs the "I own this site" tick (and the CLI's `--i-own-this`), makes about 40 requests, and is limited to 4 runs a minute. Results are labelled with the environment and filed as `site@environment`.
