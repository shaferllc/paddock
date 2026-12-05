#!/usr/bin/env bash
# Build a throwaway, fully wired WordPress site for trying Paddock's WordPress support.
#
#   scripts/seed-wordpress.sh              # classic site  -> https://demo-wordpress.test
#   scripts/seed-wordpress.sh multisite    # subdomain network -> https://demo-wordpress-ms.test (+ shop.demo-wordpress-ms.test)
#
# Needs: paddock + the daemon, php, wp-cli (`wp`), the mysql client, a running MySQL/MariaDB
# service, and network for `wp core download`. It only touches ~/Projects/Apps/paddock-demos/<site>
# and a database called demo_wordpress (or demo_wordpress_ms). Re-run any time: every step is idempotent.
# Override: PADDOCK=path/to/paddock  MYSQL_HOST=127.0.0.1  MYSQL_PORT=3306  DEMOS=dir
set -eu
MODE=${1:-classic}
PADDOCK=${PADDOCK:-paddock}
DEMOS=${DEMOS:-$HOME/Projects/Apps/paddock-demos}
MYSQL_HOST=${MYSQL_HOST:-127.0.0.1}
MYSQL_PORT=${MYSQL_PORT:-3306}
case "$MODE" in
  multisite) SITE=demo-wordpress-ms; DB=demo_wordpress_ms ;;
  *)         SITE=demo-wordpress;    DB=demo_wordpress ;;
esac
DIR="$DEMOS/$SITE"   # absolute: `paddock link` needs it
for t in php wp mysql "$PADDOCK"; do command -v "$t" >/dev/null || { echo "missing: $t" >&2; exit 1; }; done
wp_() { "$PADDOCK" wp "$SITE" -- "$@" 2> >(grep -v -E '^(Deprecated|Warning): ' >&2); }

echo "1/8 core"
mkdir -p "$DIR"
[ -f "$DIR/wp-load.php" ] || (cd "$DIR" && wp core download --quiet 2> >(grep -v '^Deprecated' >&2))

echo "2/8 database $DB on $MYSQL_HOST:$MYSQL_PORT"
mysql -h"$MYSQL_HOST" -P"$MYSQL_PORT" -uroot -e "CREATE DATABASE IF NOT EXISTS \`$DB\`"
[ -f "$DIR/wp-config.php" ] || (cd "$DIR" && wp config create --dbname="$DB" --dbuser=root --dbpass= --dbhost="$MYSQL_HOST:$MYSQL_PORT" --skip-check --quiet 2> >(grep -v '^Deprecated' >&2))

echo "3/8 link"
"$PADDOCK" link "$DIR" --name "$SITE"

echo "4/8 install"
if ! wp_ core is-installed 2>/dev/null; then
  wp_ core install --url="https://$SITE.test" --title="Paddock WordPress demo" --admin_user=admin \
    --admin_password=password --admin_email="admin@$SITE.test" --skip-email
fi
if [ "$MODE" = multisite ] && ! wp_ core is-installed --network 2>/dev/null; then
  wp_ core multisite-convert --subdomains
  wp_ site create --slug=shop --title="Shop" --email="admin@$SITE.test" 2>/dev/null || true
fi

echo "5/8 wire: database, WP_HOME/WP_SITEURL, debug log, cron, mail"
"$PADDOCK" wire "$SITE" database --apply
"$PADDOCK" wire "$SITE" wordpress --apply
"$PADDOCK" wire "$SITE" mail --apply

echo "6/8 content"
# A fresh download has no theme; without one the front page is blank.
[ -n "$(ls -d "$DIR"/wp-content/themes/*/ 2>/dev/null)" ] || wp_ theme install twentytwentyfive --activate
wp_ post create --post_title="Hello from Paddock" --post_status=publish --post_content="A post to browse." 2>/dev/null || true
wp_ rewrite structure '/%postname%/' --hard 2>/dev/null || true
if [ ! -f "$DIR/wp-content/uploads/demo-clip.bin" ]; then
  mkdir -p "$DIR/wp-content/uploads"
  head -c 3145728 /dev/urandom > "$DIR/wp-content/uploads/demo-clip.bin"   # 3 MB: curl -r 0-99 to try ranges
fi
wp_ cron event schedule demo_paddock_hook now hourly 2>/dev/null || true

echo "7/8 a captured email and some PHP noise"
wp_ eval 'wp_mail( "dev@example.com", "Hello from WordPress", "Sent through the Paddock mail catcher." );' 2>/dev/null || true
LOG="$DIR/wp-content/debug.log"
{
  printf '[%s] PHP Warning:  Undefined variable $seed in %s/wp-content/themes/demo-warning.php on line 12\n' "$(date -u '+%d-%b-%Y %H:%M:%S UTC')" "$DIR"
  printf '[%s] PHP Fatal error:  Uncaught Exception: seeded failure in %s/wp-content/plugins/demo.php:20\nStack trace:\n#0 %s/wp-includes/plugin.php(517): demo_hook()\n#1 {main}\n  thrown in %s/wp-content/plugins/demo.php on line 20\n' "$(date -u '+%d-%b-%Y %H:%M:%S UTC')" "$DIR" "$DIR" "$DIR"
} >> "$LOG"

echo "8/8 done"
echo "  site:      https://$SITE.test   (admin / password at /wp-admin/)"
echo "  wp-cli:    paddock wp $SITE -- plugin list"
echo "  viewers:   http://127.0.0.1:9912/mail  /exceptions  /logs  /cron"
echo "  uploads:   curl -sk -r 0-99 -D- -o /dev/null https://$SITE.test/wp-content/uploads/demo-clip.bin"
echo "  undo wire: paddock wire $SITE wordpress --remove   (also deletes the mail mu-plugin)"
