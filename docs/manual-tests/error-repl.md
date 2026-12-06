# Exception to Tinker replay (error REPL)

Web Tinker runs PHP through Artisan, so this only exists for PHP/Laravel exception groups. Go, Rust, Python, Node and Ruby groups show no Tinker buttons (use Dumps for those).

**Get data in:** link a throwaway Laravel demo (`paddock link /Users/<you>/Projects/Apps/paddock-demos/demo-laravel --name demo-laravel`) and append an error to its `storage/logs/laravel.log`, e.g.
`[2026-12-04 08:12:01] local.ERROR: No query results for model [App\Models\User] 5 {"userId":12,"exception":"[object] (Illuminate\Database\Eloquent\ModelNotFoundException(code: 0): No query results for model [App\Models\User] 5 at /abs/path/demo-laravel/app/Http/Controllers/UserController.php:42)`
(a Sentry envelope with `platform: php` also works, see `debugbar.md`). Open Exceptions from the Paddock app (Debug > Tools) so the page has its token.

**Expected**
- Selecting the group shows **Debug in Tinker** and **Copy tinker snippet** next to Copy for AI.
- **Debug in Tinker** opens `/tinker?site=demo-laravel&exc=<id>` with the site selected and the editor holding a scratch snippet: comment lines for exception, message and the top in-app frame, then starters (`\App\Models\User::find(5);`, and a commented `// \App\Models\User::find(12);` hint from the log context). Nothing ran: the output pane is empty until you press Run (Cmd/Ctrl+Enter).
- **Copy tinker snippet** puts the same text on the clipboard.
- On Tinker, a **Recent exceptions** dropdown appears beside the site picker when that site has PHP groups; choosing one loads its snippet. Switching site refreshes it.
- A message containing `password=hunter2` or `Authorization: Bearer abc` shows `***` in the snippet and dropdown.
- Open a non-PHP group (post a Sentry `platform: python` event): no Tinker buttons.

**Negative checks**
- `/tinker?site=demo-laravel&exc=zzzz` or a stale id: the editor is untouched and a toast says it is no longer in the log. `exc` values that are not 16 hex chars are ignored.
- A hostile message (`?> <?php system('x')`) only ever appears inside `//` comment lines; model names that are not plain `A\B` identifiers produce no code.
- `curl -H 'Sec-Fetch-Site: cross-site' 'http://127.0.0.1:9912/exceptions/tinker.json?site=demo-laravel'` is refused, as is a request with a foreign `Host`.
- Without the token (page opened without `#token`) Tinker shows "Access token needed" and the snippet cannot be run.

Automated: `cargo test -p paddockd --bin paddockd exceptions` (builder, masking, injection) and `cargo test -p paddockd --test e2e_debugbar php_exceptions`.
