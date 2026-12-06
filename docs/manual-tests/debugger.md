# Debugger (PHP step debugging over Xdebug): manual checks

Scope: **PHP only**, through Xdebug's DBGp. Go (delve) and Rust (lldb) are out of scope: they have no DBGp, and a browser front end for their debug-adapter protocols is a different tool.

The daemon listens for Xdebug on `127.0.0.1:9003` (or the port from `paddock xdebug port`) only while `paddock debug on` is active, so the port is free for an IDE otherwise. The page is `http://127.0.0.1:9912/debugger`; open it with `paddock debug open` (it carries the access token in the URL fragment).

**Setup** (demo at `~/Projects/Apps/paddock-demos/demo-xdebug`, one `index.php` with two functions, an array of arrays and an object)
1. `paddock link ~/Projects/Apps/paddock-demos/demo-xdebug` (absolute path), then `paddock xdebug on demo-xdebug`. Needs the Xdebug extension for the site's PHP (`paddock xdebug` shows "not installed" otherwise).
2. Quit your IDE's debug listener (or pick another port, below), then `paddock debug on` and `paddock debug open`.
3. Load `https://demo-xdebug.test/` in a browser. The request hangs: that is the debugger holding it.

**Expected**
- With no breakpoints the session stops on the first line; with breakpoints it runs to the first one. The source shows line numbers, the current line highlighted, a call stack and Variables (locals) and Superglobals.
- Click a line number: a red dot, and the next request stops there. Shift-click asks for a condition such as `$i == 2` (one comparison; the dot turns amber).
- Continue / Step over / Step into / Step out / Stop (keys `c n i o s`). Step into `total()` shows two stack frames; Step out returns.
- Expand `$cart`: three rows, each expandable; a long array shows "load more (N)". Values are cut at 2048 characters.
- Watch: add `$customer->name` and `$cart[0]['qty']`; they refresh at every stop.
- The Console lists connects, breaks and ends. After Continue past the last line the session shows "Finished" and the browser gets its page.
- Leave a paused session alone for 60 s: it is detached ("idle ... detached") and the page loads. A second request made while one is paused queues ("1 queued") and starts when the first ends.
- `paddock debug status` reports the state; `paddock debug off` closes the port (`lsof -i :9003` is empty) and any held request carries on.

**Negative checks**
- Port taken (start your IDE's listener, then `paddock debug on`): it fails with "port 9003 is in use ..." and `Try: paddock debug on --port 9004`. Then `paddock xdebug port 9004` so Xdebug connects there.
- Open `/debugger` without the token (plain URL): the page is read-only, controls are disabled, no source is shown. `curl -X POST http://127.0.0.1:9912/debugger/action -d '{"cmd":"continue"}'` is 403; with the token but `-H 'Sec-Fetch-Site: cross-site'` it is 403 too.
- A watch such as `strlen($a)`, `$a->b()` or `phpinfo()` is refused ("only plain variable paths"); nothing but `property_get` is ever sent. A breakpoint condition with a call (`system('id') == 1`) is refused.
- Source for `.env`, `/etc/passwd`, a `..` escape or a symlink out of the site is refused; so is any non-source extension. Files over 1 MiB are cut.
- `printf 'junk\0' | nc 127.0.0.1 9003` is dropped and logged; the listener keeps working.

**Automated:** `cargo test -p paddockd dbgp` (framing, XML, hostile packets, name and condition validators), `cargo test -p paddockd --test e2e_debugger` (a fake Xdebug drives break, step, variables, queue, idle, refusals), `cargo test -p paddockd viewer`, and the Playwright specs for the tool card and the walkthrough step (`cd app && npx playwright test tests/devtools.spec.ts tests/walkthrough.spec.ts`).

**Known gaps:** selecting a frame in the stack moves the source view only; variables are always the innermost frame's. A path with a newline is refused; other odd paths are quoted. The Debugger is not in the page-to-page jump menu (that list is in `ui.js`); use the hub.
