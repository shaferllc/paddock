#!/bin/sh
# Folder: the argument, the linked site, the MCP input, or where you are.
dir=${1:-$PADDOCK_SITE_PATH}
if [ "$PADDOCK_EVENT" = mcp ]; then
    dir=$(sed -n 's/.*"args" *: *"\([^"]*\)".*/\1/p')
    [ -n "$dir" ] || { echo "pass the project folder as args" >&2; exit 1; }
fi
dir=${dir:-$PADDOCK_CWD}
case $dir in /*) ;; *) dir=$PADDOCK_CWD/$dir ;; esac

if [ ! -f "$dir/.env.example" ]; then
    # Quiet as a hook: most projects have nothing to compare.
    [ -n "$PADDOCK_EVENT" ] && [ "$PADDOCK_EVENT" != mcp ] || echo "env-check: no .env.example in $dir"
    exit 0
fi

keys() { [ -f "$1" ] && sed -n 's/^ *\(export  *\)\{0,1\}\([A-Za-z_][A-Za-z0-9_]*\) *=.*/\2/p' "$1" | sort -u; }
have=$(keys "$dir/.env")
missing=$(keys "$dir/.env.example" | while read -r k; do
    printf '%s\n' "$have" | grep -qx "$k" || echo "$k"
done)

if [ -z "$missing" ]; then
    echo "env-check: .env has every key in .env.example"
else
    echo "env-check: missing from .env in $dir:"
    printf '%s\n' "$missing" | sed 's/^/  /'
fi
