<?php
// Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).
//
// Paddock client for PHP 7.4+ (no dependencies, no framework). Never throws, never waits more
// than 1s (except pause: true). Paddock's php-fpm pools already set DUMPS_HOST / DUMPS_PORT.
//
//   require_once 'paddock.php';
//   paddock_dump($order, 'order', 'green');
//   $stop = paddock_measure('checkout'); /* work */ $stop();
//   paddock_query('select * from users where id = ?', [1], 12.5);
//   paddock_track_request();            // posts a `request` event at shutdown
//   paddock_install_exception_handler(); // uncaught exceptions -> Errors page
//
// PDO: `$pdo = new PaddockPDO($dsn, $user, $pass);` records every query() / exec() / prepared
// statement execute(). Works with any framework that lets you pass a PDO subclass; for Laravel
// use DB::listen(fn ($q) => paddock_query($q->sql, $q->bindings, $q->time)).

/** PADDOCK_ENV, else APP_ENV, normalised: local | staging | production | custom. */
function paddock_env(): string
{
    $e = strtolower(trim((string) (getenv('PADDOCK_ENV') ?: getenv('APP_ENV'))));
    $e = ['prod' => 'production', 'stage' => 'staging', 'dev' => 'local', 'development' => 'local', 'testing' => 'local'][$e] ?? $e;
    return preg_match('/^[a-z0-9._-]{1,32}$/', $e) ? $e : 'local';
}

/** Base URL when PADDOCK_INGEST_URL and PADDOCK_INGEST_TOKEN are both set (remote ingest). */
function paddock_remote(): ?string
{
    return getenv('PADDOCK_INGEST_URL') && getenv('PADDOCK_INGEST_TOKEN') ? rtrim(getenv('PADDOCK_INGEST_URL'), '/') : null;
}

function paddock_send(array $payload, int $timeout = 1): void
{
    try {
        $payload += ['environment' => paddock_env(), 'release' => getenv('PADDOCK_RELEASE') ?: null,
            'site' => getenv('PADDOCK_SITE') ?: ($_SERVER['HTTP_HOST'] ?? basename($_SERVER['argv'][0] ?? php_sapi_name())),
            'request' => $_SERVER['REQUEST_URI'] ?? null];
        $body = json_encode($payload, JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_INVALID_UTF8_SUBSTITUTE);
        paddock_post(paddock_remote() ? paddock_remote() . '/dumps'
            : 'http://' . (getenv('DUMPS_HOST') ?: '127.0.0.1') . ':' . (getenv('DUMPS_PORT') ?: '9912') . '/',
            $body, 'application/json', $timeout);
    } catch (\Throwable $e) {
    }
}

function paddock_post(string $url, string $body, string $type, int $timeout): void
{
    $ctx = stream_context_create(['http' => ['method' => 'POST', 'header' => "Content-Type: $type\r\nX-Paddock-Env: " . paddock_env() . "\r\n"
        . (paddock_remote() ? 'Authorization: Bearer ' . getenv('PADDOCK_INGEST_TOKEN') . "\r\n" : ''), 'content' => $body,
        'timeout' => $timeout, 'ignore_errors' => true]]);
    @file_get_contents($url, false, $ctx);
}

/** Remote: POST one line to <ingest>/logs (the daemon redacts secrets). Local: a dump labelled `log:LEVEL`. */
function paddock_log(string $level, string $message, ?string $logger = null): void
{
    try {
        $level = strtolower($level);
        if (!paddock_remote()) {
            paddock_dump(['message' => $message, 'logger' => $logger], 'log:' . strtoupper($level),
                in_array($level, ['error', 'critical', 'fatal', 'alert', 'emergency'], true) ? 'red' : (strpos($level, 'warn') === 0 ? 'orange' : 'gray'));
            return;
        }
        $body = ['level' => $level, 'message' => mb_substr($message, 0, 4000, 'UTF-8'), 'logger' => $logger,
            'site' => getenv('PADDOCK_SITE') ?: ($_SERVER['HTTP_HOST'] ?? basename($_SERVER['argv'][0] ?? php_sapi_name())), 'environment' => paddock_env(),
            'time' => (int) round(microtime(true) * 1000)];
        if (getenv('PADDOCK_RELEASE')) {
            $body['release'] = getenv('PADDOCK_RELEASE');
        }
        paddock_post(paddock_remote() . '/logs', json_encode($body, JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_INVALID_UTF8_SUBSTITUTE), 'application/json', 1);
    } catch (\Throwable $e) {
    }
}

function paddock_dump($value, ?string $label = null, ?string $color = null, bool $pause = false, array $extra = []): void
{
    paddock_send(['type' => 'dump', 'value' => $value, 'label' => $label, 'color' => $color, 'pause' => $pause] + $extra,
        $pause ? 65 : 1);
}

/** Starts a timer; call the returned closure to stop it. */
function paddock_measure(string $name): \Closure
{
    $t = function (string $action) use ($name) {
        paddock_send(['type' => 'measure', 'name' => $name, 'action' => $action, 'time_ms' => microtime(true) * 1000,
            'memory' => memory_get_usage()]);
    };
    $t('start');
    return function () use ($t) { $t('stop'); };
}

function paddock_query(string $sql, array $bindings = [], float $time_ms = 0.0, array $extra = []): void
{
    paddock_send(['type' => 'query', 'sql' => $sql, 'bindings' => $bindings, 'time_ms' => $time_ms] + $extra);
}

function paddock_request(string $method, string $url, int $status, float $time_ms): void
{
    paddock_send(['type' => 'request', 'method' => $method, 'url' => $url, 'status' => $status, 'time_ms' => $time_ms, 'request' => $url]);
}

/** Call once at the top of a request; posts a `request` event when the script ends. */
function paddock_track_request(): void
{
    $start = microtime(true);
    register_shutdown_function(function () use ($start) {
        paddock_request($_SERVER['REQUEST_METHOD'] ?? 'CLI', $_SERVER['REQUEST_URI'] ?? '', http_response_code() ?: 200,
            (microtime(true) - $start) * 1000);
    });
}

/** Posts a Throwable to the Errors page (Sentry envelope on the traces port). */
function paddock_exception(\Throwable $e, string $level = 'error'): void
{
    try {
        $frames = [['filename' => $e->getFile(), 'lineno' => $e->getLine(), 'function' => '{throw}', 'in_app' => true]];
        foreach ($e->getTrace() as $f) {
            $frames[] = ['filename' => $f['file'] ?? '[internal]', 'lineno' => $f['line'] ?? 0,
                'function' => ($f['class'] ?? '') . ($f['type'] ?? '') . $f['function'], 'in_app' => !strpos($f['file'] ?? '', '/vendor/')];
        }
        $id = bin2hex(random_bytes(16));
        $now = gmdate('Y-m-d\TH:i:s\Z');
        $event = ['event_id' => $id, 'timestamp' => $now, 'platform' => 'php', 'level' => $level, 'environment' => paddock_env(),
            'release' => getenv('PADDOCK_RELEASE') ?: null,
            'server_name' => $_SERVER['HTTP_HOST'] ?? php_sapi_name(),
            'exception' => ['values' => [['type' => get_class($e), 'value' => $e->getMessage(),
                'stacktrace' => ['frames' => array_reverse($frames)]]]]]; // oldest first
        $body = json_encode(['event_id' => $id, 'sent_at' => $now]) . "\n{\"type\":\"event\"}\n"
            . json_encode($event, JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_INVALID_UTF8_SUBSTITUTE) . "\n";
        paddock_post((paddock_remote() ?: 'http://' . (getenv('DUMPS_HOST') ?: '127.0.0.1') . ':' . (getenv('PADDOCK_TRACES_PORT') ?: '4318'))
            . '/api/1/envelope/', $body, 'application/x-sentry-envelope', 1);
    } catch (\Throwable $x) {
    }
}

/** Reports uncaught exceptions, then hands them to whatever handler was installed before. */
function paddock_install_exception_handler(): void
{
    $prev = set_exception_handler(null);
    set_exception_handler(function (\Throwable $e) use ($prev) {
        paddock_exception($e, 'fatal');
        if ($prev) {
            $prev($e);
        } else {
            throw $e;
        }
    });
}

if (class_exists('PDO')) {
    class PaddockStatement extends PDOStatement
    {
        protected function __construct()
        {
        }

        public function execute(?array $params = null): bool
        {
            $t = microtime(true);
            try {
                return parent::execute($params);
            } finally {
                paddock_query($this->queryString, $params ?? [], (microtime(true) - $t) * 1000);
            }
        }
    }

    class PaddockPDO extends PDO
    {
        public function __construct($dsn, $user = null, $pass = null, $options = null)
        {
            parent::__construct($dsn, $user, $pass, $options);
            $this->setAttribute(PDO::ATTR_STATEMENT_CLASS, [PaddockStatement::class]);
        }

        #[\ReturnTypeWillChange]
        public function query($query, $fetchMode = null, ...$args)
        {
            $t = microtime(true);
            try {
                return $fetchMode === null ? parent::query($query) : parent::query($query, $fetchMode, ...$args);
            } finally {
                paddock_query($query, [], (microtime(true) - $t) * 1000);
            }
        }

        #[\ReturnTypeWillChange]
        public function exec($statement)
        {
            $t = microtime(true);
            try {
                return parent::exec($statement);
            } finally {
                paddock_query($statement, [], (microtime(true) - $t) * 1000);
            }
        }
    }
}

// Monolog: $logger->pushHandler(new PaddockMonologHandler());  (Laravel: a `custom` log channel with `via`)
if (class_exists('Monolog\\Handler\\AbstractProcessingHandler')) {
    class PaddockMonologHandler extends \Monolog\Handler\AbstractProcessingHandler
    {
        protected function write($record): void
        {
            // Monolog 3 passes a LogRecord object, Monolog 1/2 an array.
            $r = is_array($record) ? $record : $record->toArray();
            $l = strtolower((string) ($r['level_name'] ?? 'info'));
            $l = ['notice' => 'info', 'alert' => 'critical', 'emergency' => 'critical'][$l] ?? $l; // daemon levels: error|warning|info|debug|critical
            paddock_log($l, (string) $r['message'], $r['channel'] ?? null);
        }
    }
}
