# Security Policy

## Supported versions

Security fixes are made against the latest released version.

## Reporting a vulnerability

Please do not open a public issue for security problems. Report them privately
through GitHub: https://github.com/shaferllc/dply-local/security/advisories/new

Include what you found, how to reproduce it, and the affected version. You
should get an acknowledgement within a few days. We will coordinate a fix and a
disclosure date with you.

## Scope

Of particular interest: the privileged helper (`paddock-helper`), the daemon's
control socket and proxy (`paddockd`), certificate and CA handling, and the
update-signing path of the macOS app.
