# PHP settings

```
paddock php ini set memory_limit 1G                 # every site
paddock php ini set max_execution_time 300 --site shop
paddock php ini list --site shop
paddock php ini unset memory_limit
```

A site's value wins over the global one, and both win over your system php.ini (and over Paddock's WordPress upload limits). Your PHP's own ini files are never edited.

A site with settings runs in its own php-fpm pool, restarted when you change them. `ini_set()` in your code still works.

Limits: web requests only (`php` and `artisan` in a terminal keep your system settings); one line per value; extensions are switched with `paddock php ext`, not here.
