#!/usr/bin/env bash
# Create a sample API client collection ("sample") for the demo-api site. It writes the same plain
# 0600 JSON files the page saves (no daemon call, nothing leaves this machine), so re-running resets it.
# The daemon reads the files on every page load. PADDOCK_DIR overrides ~/.paddock; SITE_HOST the site
# (default demo-api.test).
set -eu
D=${PADDOCK_DIR:-$HOME/.paddock}/api/sample
HOST=${SITE_HOST:-demo-api.test}
umask 077
mkdir -p "$D"
chmod 700 "$D" "$(dirname "$D")"
cat >"$D/_env.json" <<EOF
{
  "local": {
    "base": { "value": "https://$HOST", "secret": false },
    "token": { "value": "demo-token", "secret": true }
  },
  "staging": {
    "base": { "value": "https://staging.$HOST", "secret": false },
    "token": { "value": "not-the-real-one", "secret": true }
  }
}
EOF
cat >"$D/list-users.json" <<'EOF'
{
  "method": "GET",
  "url": "{{base}}/api/users",
  "headers": [["Accept", "application/json"], ["Authorization", "Bearer {{token}}"]],
  "query": [["limit", "5"]],
  "body": { "kind": "none", "text": "", "fields": [] },
  "examples": []
}
EOF
cat >"$D/get-user.json" <<'EOF'
{
  "method": "GET",
  "url": "{{base}}/api/users/1",
  "headers": [["Authorization", "Bearer {{token}}"]],
  "query": [],
  "body": { "kind": "none", "text": "", "fields": [] },
  "examples": []
}
EOF
cat >"$D/create-user.json" <<'EOF'
{
  "method": "POST",
  "url": "{{base}}/api/users",
  "headers": [["Authorization", "Bearer {{token}}"]],
  "query": [],
  "body": { "kind": "json", "text": "{\n  \"name\": \"Ada Lovelace\",\n  \"email\": \"ada@example.com\"\n}", "fields": [] },
  "examples": []
}
EOF
chmod 600 "$D"/*.json
echo "wrote $D (list-users, get-user, create-user; envs local + staging)"
echo "done: open http://${PADDOCK_DUMPS:-127.0.0.1:9912}/api (from the Paddock app for the token), pick collection \"sample\""
