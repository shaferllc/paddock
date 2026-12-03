# SMS catcher

Paddock captures text messages the way it captures mail: your app "sends" an
SMS to a local HTTP endpoint, and the message lands in `~/.paddock/sms` instead
of a phone. Read them with `paddock sms`, or in the app under Debug, SMS.

- Listens on `127.0.0.1:1026` (override with `PADDOCK_SMS_PORT`). Loopback only.
- Also reachable as `http://sms.test/` when the daemon proxy is set up.
- Credentials are never checked, stored or logged. Any account SID, auth token or
  API secret is accepted; `Authorization` headers and `auth_token` / `api_secret`
  fields are dropped before anything is written.
- Requests over 64 KB are refused (413). The newest 500 messages are kept.
- It refuses browsers: any request with an `Origin` header, a cross-site
  `Sec-Fetch-Site`, a `Host` other than `127.0.0.1` / `localhost` / `[::1]` /
  `sms.test`, or a non-form/JSON POST gets a 403/415, and no CORS headers are
  sent. Server-side SDKs and curl are unaffected.

## Endpoints

| Provider | Request | Response |
| --- | --- | --- |
| Twilio REST | `POST /2010-04-01/Accounts/{sid}/Messages.json` (form: `To`, `From`, `Body`, `MessagingServiceSid`, `StatusCallback`, `MediaUrl`) | `201`, a Twilio message resource (`sid` `SM...`, `status` `queued`) |
| Twilio list/fetch | `GET /2010-04-01/Accounts/{sid}/Messages.json` (`?To=&From=&PageSize=`), `GET .../Messages/{sid}.json` | Twilio list / resource |
| Vonage SMS | `POST /sms/json` (form or JSON: `api_key`, `api_secret`, `from`, `to`, `text`) | `{"message-count":"1","messages":[{"status":"0",...}]}` |
| Vonage Messages | `POST /v1/messages` (JSON) | `202 {"message_uuid": ...}` |
| Generic | `POST /sms` (JSON or form: `to`, `from`, `body`) | `201 {"id": ...}` |

## Simulating failures

- A recipient whose digits end in `0000` (for example `+15550000`) always fails
  with the provider's own error shape: Twilio `400 {"code":21211,...}`, Vonage
  `status` `29` (`Non White-listed Destination`), Messages API and generic `422`.
  The message is still recorded, marked `failed`.
- `paddock sms fail-next [--code N] [--count M]` fails the next M messages
  (default 1). Default codes: Twilio `20500` (HTTP 500), Vonage `5`, others HTTP
  500. For Twilio, `--code 20429` gives HTTP 429, `20003` gives 401; for the
  Messages API and generic endpoint a code in 400-599 is used as the HTTP status.

## CLI

All commands take `--json`.

```
paddock sms list [--to N] [--limit N]
paddock sms show <id>
paddock sms latest [--to N]
paddock sms wait [--to N] [--contains TEXT] [--timeout 30] [--new]   # exit 0 and print, or exit 1 on timeout
paddock sms clear
paddock sms config            # port, base URL, env values, endpoints
paddock sms fail-next [--code N] [--count M]
paddock sms send [--to N] [--from N] [--body TEXT]
```

`wait` returns the newest matching message. Pass `--new` to ignore messages that
were already there when it started (use it in tests that trigger an SMS and then
wait for it). `--to` compares digits, so `+1 555 123 4567` matches `15551234567`.

Mail has the same helpers: `paddock mail latest|wait|delete|config`.

## Laravel

Run `paddock wire <site> sms` to preview, and `--apply` to write (a backup goes
to `.env.paddock.bak`, like every `wire` change). It sets `PADDOCK_SMS_URL` and
dummy `TWILIO_ACCOUNT_SID`, `TWILIO_AUTH_TOKEN`, `TWILIO_FROM`, `VONAGE_KEY`,
`VONAGE_SECRET`, `VONAGE_SMS_FROM`. Values already in the file are kept. `sms` is
not part of `wire <site> all`.

Env alone does not redirect the official SDKs, because neither takes an
environment variable for its base URL. Add this to `AppServiceProvider::register`:

```php
if ($url = env('PADDOCK_SMS_URL')) {
    // Twilio: wrap the SDK's curl client and rewrite the host.
    $this->app->singleton(\Twilio\Rest\Client::class, function () use ($url) {
        $http = new class($url) extends \Twilio\Http\CurlClient {
            public function __construct(private string $base) { parent::__construct(); }
            public function request($method, $url, $params = [], $data = [], $headers = [], $user = null, $password = null, $timeout = null): \Twilio\Http\Response {
                return parent::request($method, preg_replace('#^https://api\.twilio\.com#', $this->base, $url), $params, $data, $headers, $user, $password, $timeout);
            }
        };
        return new \Twilio\Rest\Client(env('TWILIO_ACCOUNT_SID'), env('TWILIO_AUTH_TOKEN'), null, null, $http);
    });

    // Vonage: base URLs are client options.
    $this->app->singleton(\Vonage\Client::class, fn () => new \Vonage\Client(
        new \Vonage\Client\Credentials\Basic(env('VONAGE_KEY'), env('VONAGE_SECRET')),
        ['base_rest_url' => $url, 'base_api_url' => $url],
    ));
}
```

The Twilio part follows twilio-php's documented custom `HttpClient` extension
point (`new Client($sid, $token, null, null, $httpClient)`). The Vonage options
`base_rest_url` / `base_api_url` come from vonage-php-sdk-core's client options.
Neither has been run against this catcher end to end; if a package version
differs, the HTTP-facade alternative below needs no SDK behaviour at all.

### Alternative: a notification channel that posts over HTTP

This works with any Laravel version and never touches an SDK:

```php
// app/Notifications/Channels/PaddockSmsChannel.php
namespace App\Notifications\Channels;

use Illuminate\Http\Client\Factory as Http;
use Illuminate\Notifications\Notification;

class PaddockSmsChannel
{
    public function send($notifiable, Notification $notification): void
    {
        $sms = $notification->toPaddockSms($notifiable); // ['to' => ..., 'body' => ...]
        app(Http::class)->asJson()->post(rtrim(env('PADDOCK_SMS_URL'), '/').'/sms', [
            'to' => $sms['to'], 'from' => $sms['from'] ?? config('services.twilio.from'), 'body' => $sms['body'],
        ])->throw();
    }
}
```

Use `via()` to return `PaddockSmsChannel::class` when `app()->isLocal()` and the
real channel otherwise. `throw()` raises on the simulated failures, so your error
handling is exercised.

### Alternative: log driver

If you only need to see the text, have a local channel `Log::info()` it. You
lose the viewer, `paddock sms wait`, and failure simulation.

### Mail

`paddock wire <site> mail --apply` sets `MAIL_MAILER=smtp`, `MAIL_HOST=127.0.0.1`,
`MAIL_PORT` (1025), `MAIL_USERNAME=<site>` (this files the message under that
site's mailbox; any password works), `MAIL_PASSWORD=null`, `MAIL_ENCRYPTION=null`,
and `MAIL_FROM_ADDRESS=hello@<site>.test` when it was missing or Laravel's
`hello@example.com`. Laravel 11+'s `MAIL_SCHEME` is set to `null` if present.
`paddock mail wait --search "reset" --timeout 20` blocks until a matching mail
arrives (exit 1 on timeout).

## Node (fetch)

```js
const base = process.env.PADDOCK_SMS_URL ?? "http://127.0.0.1:1026";
const res = await fetch(`${base}/sms`, {
  method: "POST",
  headers: { "content-type": "application/json" },
  body: JSON.stringify({ to: "+15551234567", from: "+15557654321", body: "Your code is 4821" }),
});
console.log(res.status, await res.json()); // 201 { id: "..." }
```

For the official `twilio` / Vonage Node packages, redirecting the base URL
depends on the package version and was not verified here; the generic endpoint
above (or the Twilio-shaped URL with a form body) always works.

## curl

```sh
# Twilio REST
curl -s -u ACtest:anytoken http://127.0.0.1:1026/2010-04-01/Accounts/ACtest/Messages.json \
  --data-urlencode "To=+15551234567" --data-urlencode "From=+15557654321" --data-urlencode "Body=Hello"

# Vonage SMS
curl -s http://127.0.0.1:1026/sms/json -H 'content-type: application/json' \
  -d '{"api_key":"k","api_secret":"s","from":"Acme","to":"15551234567","text":"Hello"}'

# Generic
curl -s http://127.0.0.1:1026/sms -H 'content-type: application/json' \
  -d '{"to":"+15551234567","body":"Hello"}'

paddock sms latest
paddock sms wait --contains Hello --timeout 10
```
