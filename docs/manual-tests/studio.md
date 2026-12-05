# ORM studio launchers and DATABASE_URL-only sites: manual checks

Use throwaway sites under `~/Projects/Apps/paddock-demos` (link with ABSOLUTE paths); never a real site.

**Setup**
```
D=~/Projects/Apps/paddock-demos
mkdir -p $D/demo-studio-prisma/prisma $D/demo-studio-rails/config $D/demo-studio-rust
echo 'datasource db { provider = "postgresql" }' > $D/demo-studio-prisma/prisma/schema.prisma
echo 'DATABASE_URL="postgresql://postgres:p%40ss@127.0.0.1:5432/demo_prisma"' > $D/demo-studio-prisma/.env
touch $D/demo-studio-rails/Gemfile $D/demo-studio-rails/config/application.rb
echo 'DB_CONNECTION=pgsql
DB_DATABASE=demo_rails' > $D/demo-studio-rails/.env
printf '[dependencies]\nsqlx = "0.8"\n' > $D/demo-studio-rust/Cargo.toml
echo 'DATABASE_URL=mysql://root@127.0.0.1:3306/demo_rust' > $D/demo-studio-rust/.env
for s in prisma rails rust; do paddock link $D/demo-studio-$s --name demo-studio-$s; done
```

**Studio**
- `paddock studio demo-studio-prisma` prints `cd <abs dir>` and `DATABASE_URL=postgresql://postgres:p%40ss@127.0.0.1:5432/demo_prisma npx prisma studio`, plus "run it with ... --run". Nothing is executed.
- `paddock studio demo-studio-rails` shows `bundle exec rails dbconsole` and `... rails console` with `DATABASE_URL=postgresql://postgres@127.0.0.1:5432/demo_rails`.
- `paddock studio demo-studio-rust` shows `DATABASE_URL=mysql://root@127.0.0.1:3306/demo_rust sqlx migrate run` and "print only".
- `paddock --json studio demo-studio-prisma` is a JSON array with `tool`, `env`, `commands` (argv arrays), `runnable`.
- `paddock studio demo-studio-prisma --run` (needs Node): Prisma Studio starts in the demo directory with that DATABASE_URL; Ctrl-C ends it.
- Quick run check without Prisma installed: put a fake `npx` first on PATH that prints `$PWD $DATABASE_URL "$@"`; `--run` prints it with `drizzle-kit studio` / `prisma studio` as separate args.

**Negative checks**
- `paddock studio demo-studio-rust --run` fails: "Print-only ... run `paddock studio` and copy the command". Migrations are never started by Paddock.
- A site with two tools (add an `artisan` file to the prisma demo): `--run` fails asking for `--tool`; `--tool rails` says it was not detected.
- A site with no database keys: "has no database Paddock can see ... `paddock wire <site> database --apply`".
- A project with none of the known tools: "no known ORM or data tool found".
- A SQLite site is refused with the file path.

**DATABASE_URL-only sites** (`demo-studio-prisma`, `demo-studio-rust` have no `DB_*` keys)
- `paddock db test demo-studio-prisma` (service running on 5432): the output ends with a `# This site's .env (DATABASE_URL)` block whose URL names `demo_prisma_test` and keeps the user, percent-encoded password and query.
- `paddock db share demo-studio-rust --with demo-studio-prisma`: only the `DATABASE_URL` line of the prisma demo changes (password masked in the output; other keys and comments untouched); no `DB_*` keys appear. `paddock db unshare demo-studio-prisma` restores the file byte for byte.
- Branch-aware databases (`paddock db attach`) read the base name from `DATABASE_URL` when `DB_DATABASE` is absent.

**Postgres schemas** (service running)
- In a demo database: `CREATE SCHEMA crm; CREATE TABLE crm.contacts(email varchar(40), api_key char(12));` insert a row, link a demo site to it and `paddock db export <site> --redact --file /tmp/x.paddockdb`: output lists `crm.contacts.email`, `crm.contacts.api_key`; the bundle manifest has `crm.contacts` with a row count; the dump holds no raw values.
- Add `CREATE TABLE crm.vault(secret_blob bytea)`: the export is refused, naming `crm.vault.secret_blob`, and no bundle is written.

Automated: `cargo test -p paddock-core studio dburl dbshare branchdb`, `cargo test -p paddock --test studio_cli`, `cargo test -p paddockd --test e2e_dbshare` (real Postgres/MySQL, schema case).
Not covered: MCP (`studio` read tool), non-public-schema redaction on MySQL (it has none).
