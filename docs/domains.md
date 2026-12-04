# Extra domains

A site answers on `<name>.<suffix>` for every configured suffix (`paddock tld`).
`paddock domains` gives it more names.

```sh
paddock domains                          # every site with extra domains
paddock domains list blog                # just one site
paddock domains add blog shop            # shop.test (every suffix) -> blog
paddock domains add blog api.blog.test   # one exact host
paddock domains add blog '*.cdn'         # any subdomain of cdn.<suffix>
paddock domains rm blog shop
paddock domains wildcard blog on         # *.blog.test -> blog
```

`--json` on the list gives `{"domains": [{"site", "hosts"}]}`.

## Rules

- A name without a suffix (`shop`) is relative: it answers on every configured
  suffix. A name already ending in a suffix (`shop.blog.test`) is used as is.
- A `*.name` alias covers any depth below `name`, never `name` itself. An exact
  name beats a wildcard; among wildcards the most specific wins.
- `wildcard on` makes `a.b.blog.test` reach `blog`. A linked worktree site such
  as `feature.blog` still wins over the wildcard.
- A name that would shadow another site, or is already another site's extra
  domain, is refused.
- Changes are saved to the config (`aliases`, `wildcards`) and applied at once.

## Resolution and HTTPS

With wildcard DNS (the default) every name under a suffix already resolves. An
extra domain on a suffix paddock doesn't serve (`x.other.test` is fine;
`x.example.com` is not) needs DNS of its own. In hosts-file mode the extra
names are written to the paddock block of `/etc/hosts`; a hosts file can't hold
a wildcard, so `*.name` entries and `wildcard on` need wildcard DNS.
Certificates are minted per host on demand, so HTTPS works for every extra name.

Not yet covered: changing the primary suffix while aliases carry the old one
(`domains::plan_migration` exists in core but has no command).
