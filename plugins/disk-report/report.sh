#!/bin/sh
log=$PADDOCK_PLUGIN_DATA/sizes.log
escape() { sed 's/&/\&amp;/g; s/</\&lt;/g; s/>/\&gt;/g'; }

case $1 in
site)
    dir=${2:-${PADDOCK_SITE_PATH:-$PADDOCK_CWD}}
    cd "$dir" || exit 1
    sizes=$(du -sk ./* ./.[!.]* 2>/dev/null | sort -rn | head -15 |
        awk -F'\t' '{ printf "%8.1f MB  %s\n", $1 / 1024, substr($2, 3) }')
    if [ "$PADDOCK_EVENT" = page ]; then
        printf '<h2>Largest folders and files</h2><pre>'
        printf '%s\n' "$sizes" | escape
        printf '</pre>'
    else
        printf '%s\n' "$sizes"
    fi
    ;;
record)
    # The plugin data folder is <paddock>/plugin-data/<name>.
    kb=$(du -sk "$PADDOCK_PLUGIN_DATA/../.." 2>/dev/null | cut -f1)
    echo "$(date +%Y-%m-%d) $kb" >>"$log"
    ;;
history)
    printf '<h2>Paddock folder, by day</h2><pre>'
    if [ -s "$log" ]; then
        tail -30 "$log" | awk '{ printf "%s  %8.1f MB\n", $1, $2 / 1024 }'
    else
        echo "Nothing recorded yet. Run: paddock disk-report:record"
    fi
    printf '</pre>'
    ;;
esac
