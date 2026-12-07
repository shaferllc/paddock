# Manual test: one-click project commands

Needs Paddock running, a PostgreSQL service, git, composer, node, and a Laravel
repository you can reach over ssh or https. These steps run its code.

1. Sites > Clone repo. Paste `ext::sh`: refused. Paste the real URL, pick a folder.
2. The commands are listed and nothing has been installed. Press "Don't run": the
   folder holds only the clone.
3. `paddock repo setup <folder>`, approve. Expect `.env` created, database made,
   migrations and seeds run, `https://<name>.test` opens.
4. Run it again: no prompt, `.env` unchanged ("Keeping your existing .env").
5. Add `[actions] test = "php artisan test"` to `paddock.toml`: the next run asks
   again, and a "test" button appears in the site's panel.
6. Start, then Stop: dev server and queue worker go up and down; databases stay up.
7. Put two sites in a project; Overview > Start all, Stop all.
8. Edit a tracked file, Update: refused. Revert, push a commit upstream that
   changes `composer.json`, Update: pulls, then asks again.
9. Add a row, Reset database: a `pre-reset` snapshot exists and the row is gone;
   `paddock snapshot restore <site>` brings it back.
10. Set `DB_HOST=db.example.com`, Reset: refused before anything runs.
11. Stop Redis (with `services = ["redis"]`), "Why won't it start?": the fix starts it.
12. Cancel a setup during `composer install`: `pgrep -f composer` is empty.
