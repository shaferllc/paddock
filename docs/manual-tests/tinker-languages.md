# Manual test: Tinker languages

Needs the daemon rebuilt and running (`paddock tinker --web` for the page).

1. Pick a site that is not PHP. The language picker shows its language and says
   the project is not trusted.
2. Run the starter. It works, outside the project.
3. `paddock tinker trust <site>`, then run code that imports the project:
   Django `User.objects.count()`, Rails `User.count` (a `query` line appears),
   Go `import "<module>/<pkg>"`, Rust a function from `src/lib.rs`.
4. Break line 2 of a snippet. The error names line 2.
5. Pick SQL. `select * from <table> limit 5` shows a table in the app.
   `delete from <table>` fails until "Allow writes" is on.
6. Switch language with your own code in the editor. The code is not replaced.
7. Choose a saved connection. The language picker is disabled (PHP).
8. `echo 'sleep 60' | paddock tinker run --lang bash --timeout 2000` stops after
   a few seconds, and `ls $TMPDIR | grep paddock-run` is empty.

9. C#: `dotnet build` a trusted class library, then `using` its namespace.
10. Node with `pg`, Elixir with Ecto, Rust with Diesel or sqlx: `query` lines
    appear. `Rails.logger.info "x"` shows a log line.

Not covered by automated tests: Ecto, Diesel, sqlx, real Node drivers and
winston, a live Postgres or MySQL for SQL, and
Django / Rails / Flask / FastAPI boot.

## Completion, magic comments, snippets, Elixir

1. In an untrusted Django (or Rails) site, type `Post.objects.` (`Post.`): nothing is offered. Run `paddock tinker trust <site>`: the model's members appear.
2. With JavaScript picked, type `import os from 'node:os'` and then `os.`: `platform` is offered.
3. Run `x = 40  # ?`, `sum([x])  # time`, `x + 2` as Python: 40 and a duration show beside their lines, and the result is 42.
4. Save a Python snippet, switch the picker to Ruby, load it: the picker returns to Python.
5. Pick Elixir: keywords, atoms and comments are coloured.
