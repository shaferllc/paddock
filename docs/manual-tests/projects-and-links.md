# Projects, groups and links: manual checks

Setup: daemon running, three linked sites `alpha`, `beta`, `gamma` (`paddock link <dir> --name alpha`...).

**CLI**
1. `paddock project add "Acme Corp" alpha beta` then `paddock project`: one project `acme-corp (2)`, `gamma` listed as in no project. `--json` has `projects[0].count == 2` and `unassigned == ["gamma"]`.
2. `paddock group add internal beta gamma`; `paddock project show acme-corp` shows `beta  [group: internal]`.
3. `paddock project rename "acme corp" acme`: `paddock sites --json` shows `"project": "acme"` on both. Renaming a missing project errors.
4. `paddock links set alpha prod https://acme.example` and `staging https://stg.acme.example`; `paddock links alpha` lists both. `paddock links open alpha` opens production in the browser; `... open alpha staging` opens staging.
5. Refused, with nothing stored (`paddock links alpha` unchanged): `links set alpha repo "javascript:alert(1)"`, `data:text/html,x`, `ftp://x.com`, `https://user:pw@evil.test`, `https://a b.com`, a 3000-character URL. `links set alpha nope https://x.com` lists the valid keys.
6. `links add alpha Figma https://figma.com/f`, `links open alpha figma` opens it, `links unset alpha figma` removes it. A 21st custom link is refused.
7. `links set alpha health https://example.com` then `links check`: a tick, a status code and a time. Point `health` at `http://127.0.0.1:1`: a cross, `unreachable`, exit code 1. A URL that redirects reports the 3xx, not the destination.
8. Edit `~/.paddock/config.toml` by hand: add `repo = "javascript:alert(1)"` under `[site_links.alpha]`. `paddock sites --json` omits it and the app shows no Open button for it.
9. `paddock unlink alpha`: `config.toml` has no `alpha` under `[projects]`, `[groups]` or `[site_links]`. `paddock unpark <dir>` of a folder with sites does the same for those sites.
10. `paddock project delete acme`: sites stay, project cleared.

**App**
1. Sites: sections per project with counts; a group appears as a small heading inside its project. Switch By group / All; reload: the choice and any collapsed sections persist.
2. Project chips filter the list; "No project" shows the rest; All resets.
3. `prod` (green) and `staging` (blue) badges in a row open the right site in the browser; a site with no links shows none.
4. Overview on a project: table of sites with live and staging buttons and owner.
5. Site drawer, Overview: type a URL into Live and tab away: saved. Type `javascript:alert(1)`: a toast refuses it. Clear a field: the Open button goes. Add a custom link, open it, remove it. Change the project to *New project...* and create one.
6. Dark and light themes: chips, section headers and badges are readable in both.

**Export and import**
1. Give a site a project, group and links; `paddock export --out /tmp/s.toml`: `[projects]`, `[groups]` and `[links.<site>]` are present.
2. Edit the file: set a `production` to `javascript:alert(1)` and a project to 60 characters. `paddock import-setup /tmp/s.toml` lists skipped entries as notes and still plans the rest.
3. On a machine (or `--home`) with the site linked and no project: `--apply` sets them. Re-run: nothing to change. A site that already has a project keeps it.
