<?php
/*
 * Paddock Tinker runner. Piped to `php -` on stdin; the request arrives as
 * base64 JSON in PADDOCK_TINKER_REQ. Prints NDJSON events (one JSON object per
 * line) on stdout and nothing else. Contract: docs/tinker-protocol.md.
 *
 * Self-contained: needs nothing but the target app's own vendor/. Opens no
 * sockets, writes nothing itself, evaluates nothing but the user's code.
 * Must stay valid on PHP 8.0 through 8.5.
 */

if (PHP_VERSION_ID < 80000) {
    fwrite(STDERR, "Paddock Tinker needs PHP 8.0 or newer (found " . PHP_VERSION . ")\n");
    exit(3);
}

final class PaddockTinkerGuard
{
    public function __destruct()
    {
        PaddockTinker::finish();
    }
}

/** Engine: event output, output capture, boot, evaluation. */
final class PaddockTinker
{
    public static $fh;
    public static $nonce = '';
    public static $t0 = 0;
    public static $req = [];
    public static $opts = [];
    public static $cwd = '';
    public static $curLine = null;
    public static $ok = true;
    public static $final = false;
    public static $queries = 0;
    public static $queryMs = 0.0;
    public static $base = 0;
    public static $reserve = '';
    public static $booting = true;
    public static $driver = null;
    public static $frameworkVersion = null;
    public static $value = null;
    public static $self = '';
    public static $db = null;
    public static $guard = null;
    public static $prefix = '';
    public static $uses = [];
    public static $ns = '';
    public static $pendingWarning = null;

    // ------------------------------------------------------------ events

    public static function emit(array $e): void
    {
        if (self::$nonce !== '') {
            $e['n'] = self::$nonce;
        }
        $json = json_encode($e, JSON_INVALID_UTF8_SUBSTITUTE | JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_PRESERVE_ZERO_FRACTION | JSON_UNESCAPED_SLASHES);
        if ($json === false) {
            $json = '{"t":"warning","severity":"warning","message":"event could not be encoded","file":"","line":0}';
            if (self::$nonce !== '') {
                $json = substr($json, 0, -1) . ',"n":' . json_encode(self::$nonce) . '}';
            }
        }
        $json .= "\n";
        $len = strlen($json);
        $off = 0;
        while ($off < $len) {
            $w = @fwrite(self::$fh, $off === 0 ? $json : substr($json, $off));
            if ($w === false || $w === 0) {
                break;
            }
            $off += $w;
        }
    }

    public static function ms(): float
    {
        return round((hrtime(true) - self::$t0) / 1e6, 2);
    }

    /** Source line (in the user's snippet) that is currently executing. */
    public static function userLine(): ?int
    {
        $line = null;
        foreach (debug_backtrace(DEBUG_BACKTRACE_IGNORE_ARGS) as $f) {
            if (isset($f['file'], $f['line']) && str_contains($f['file'], "eval()'d code")) {
                $line = $f['line'];
            }
        }
        return $line ?? self::$curLine;
    }

    public static function obCb($buf, $phase)
    {
        if ($buf === '' || self::$final) {
            return '';
        }
        try {
            self::emit(['t' => 'stdout', 'line' => self::userLine(), 'text' => (string) $buf]);
        } catch (\Throwable) {
        }
        return '';
    }

    public static function normFile($file): string
    {
        $file = (string) $file;
        if (str_contains($file, "eval()'d code")) {
            return 'tinker';
        }
        return $file;
    }

    // ------------------------------------------------------------ errors

    public static function errorHandler($no, $str, $file = '', $line = 0)
    {
        if (!(error_reporting() & $no)) {
            return true;
        }
        if (self::$booting) {
            return true; // framework boot noise (deprecations on new PHP) is not the user's
        }
        $sev = match (true) {
            $no === E_WARNING || $no === E_USER_WARNING || $no === E_CORE_WARNING || $no === E_COMPILE_WARNING => 'warning',
            $no === E_NOTICE || $no === E_USER_NOTICE => 'notice',
            $no === E_DEPRECATED || $no === E_USER_DEPRECATED => 'deprecated',
            $no === E_USER_ERROR || $no === E_RECOVERABLE_ERROR => 'error',
            default => 'strict',
        };
        $inUser = str_contains((string) $file, "eval()'d code");
        self::emit([
            't' => 'warning',
            'severity' => $sev,
            'message' => (string) $str,
            'file' => self::normFile($file),
            'line' => $inUser ? (int) $line : (self::userLine() ?? (int) $line),
        ]);
        return true;
    }

    public static function trace(\Throwable $e): array
    {
        $out = [];
        foreach ($e->getTrace() as $f) {
            $file = $f['file'] ?? '';
            if ($file === self::$self || str_starts_with($file, self::$self . '(')) {
                if (!str_contains($file, "eval()'d code")) {
                    continue;
                }
            }
            $call = $f['function'] ?? '';
            if (isset($f['class'])) {
                $call = $f['class'] . ($f['type'] ?? '::') . $call;
            }
            if ($call === 'eval' || $call === 'PaddockTinker::run') {
                continue;
            }
            $out[] = ['file' => self::normFile($file), 'line' => (int) ($f['line'] ?? 0), 'call' => $call . '()'];
            if (count($out) >= 60) {
                break;
            }
        }
        return $out;
    }

    public static function emitThrowable(\Throwable $e): void
    {
        $file = $e->getFile();
        self::emit([
            't' => 'error',
            'class' => get_class($e),
            'message' => $e->getMessage(),
            'file' => self::normFile($file),
            'line' => $e->getLine(),
            'trace' => self::trace($e),
        ]);
        self::$ok = false;
    }

    public static function exceptionHandler(\Throwable $e): void
    {
        self::emitThrowable($e);
    }

    // ------------------------------------------------------------ lifecycle

    public static function init(): void
    {
        self::$t0 = hrtime(true);
        self::$self = __FILE__;
        self::$fh = fopen('php://stdout', 'wb');
        $raw = getenv('PADDOCK_TINKER_REQ');
        if ($raw === false || $raw === '') {
            fwrite(STDERR, "PADDOCK_TINKER_REQ is not set\n");
            exit(2);
        }
        // Don't leak a (possibly large) request into child processes the code spawns.
        putenv('PADDOCK_TINKER_REQ');
        unset($_ENV['PADDOCK_TINKER_REQ'], $_SERVER['PADDOCK_TINKER_REQ']);
        $json = base64_decode($raw, true);
        $req = $json === false ? null : json_decode($json, true);
        if (!is_array($req)) {
            fwrite(STDERR, "PADDOCK_TINKER_REQ is not valid base64 JSON\n");
            exit(2);
        }
        self::$req = $req;
        self::$nonce = isset($req['nonce']) && is_string($req['nonce']) ? $req['nonce'] : '';
        $o = is_array($req['options'] ?? null) ? $req['options'] : [];
        self::$opts = [
            'trace_queries' => (bool) ($o['trace_queries'] ?? true),
            'max_depth' => max(0, (int) ($o['max_depth'] ?? 6)),
            'max_items' => max(1, (int) ($o['max_items'] ?? 200)),
            'max_string' => max(16, (int) ($o['max_string'] ?? 20000)),
            'max_nodes' => max(50, (int) ($o['max_nodes'] ?? 20000)),
            'magic_comments' => (bool) ($o['magic_comments'] ?? true),
            'timeout_ms' => max(0, (int) ($o['timeout_ms'] ?? 30000)),
            'read_only' => (bool) ($o['read_only'] ?? false),
            'custom_driver_trusted' => (bool) ($o['custom_driver_trusted'] ?? false),
        ];
        self::$cwd = is_string($req['cwd'] ?? null) && $req['cwd'] !== '' ? $req['cwd'] : (string) getcwd();
        if (is_dir(self::$cwd)) {
            @chdir(self::$cwd);
        }
        @ini_set('display_errors', '0');
        @ini_set('html_errors', '0');
        error_reporting(-1);
        self::$reserve = str_repeat('x', 65536);

        ob_start([self::class, 'obCb'], 1, PHP_OUTPUT_HANDLER_FLUSHABLE);
        self::$base = ob_get_level();
        set_error_handler([self::class, 'errorHandler']);
        set_exception_handler([self::class, 'exceptionHandler']);
        register_shutdown_function([self::class, 'shutdown1']);
        self::$guard = new PaddockTinkerGuard();
    }

    public static function shutdown1(): void
    {
        // Registered first, so it runs before the user's shutdown functions; queue the
        // real finish behind everything they registered.
        register_shutdown_function([self::class, 'finish']);
    }

    public static function finish(): void
    {
        if (self::$final) {
            return;
        }
        self::$reserve = '';
        // Fold any buffers the user left open into ours.
        $guard = 0;
        while (ob_get_level() > self::$base && $guard++ < 100) {
            if (!@ob_end_flush()) {
                break;
            }
        }
        $err = error_get_last();
        if ($err && in_array($err['type'], [E_ERROR, E_CORE_ERROR, E_COMPILE_ERROR, E_PARSE], true)) {
            self::emit([
                't' => 'error',
                'class' => $err['type'] === E_PARSE ? 'ParseError' : 'FatalError',
                'message' => $err['message'],
                'file' => self::normFile($err['file']),
                'line' => $err['line'],
                'trace' => [],
            ]);
            self::$ok = false;
        }
        if (self::$db !== null) {
            try {
                self::$db->rollBack();
            } catch (\Throwable) {
            }
        }
        // Anything buffered by our own handler goes out before `end`.
        if (ob_get_level() >= self::$base) {
            @ob_flush();
        }
        self::$final = true; // later output (destructors) is discarded by obCb
        self::emit([
            't' => 'end',
            'ms' => self::ms(),
            'memory_peak' => memory_get_peak_usage(true),
            'queries' => self::$queries,
            'ok' => self::$ok,
        ]);
    }

    public static function start(): void
    {
        $e = [
            't' => 'start',
            'driver' => self::$driver ? self::$driver['id'] : 'plain',
            'php' => PHP_VERSION,
            'sapi' => PHP_SAPI,
            'cwd' => (string) getcwd(),
        ];
        if (self::$frameworkVersion !== null) {
            $e['framework_version'] = (string) self::$frameworkVersion;
        }
        self::emit($e);
        if (self::$pendingWarning !== null) {
            self::emit(['t' => 'warning', 'severity' => 'warning', 'message' => self::$pendingWarning, 'file' => '', 'line' => 0]);
            self::$pendingWarning = null;
        }
    }

    // ------------------------------------------------------------ boot

    /** Detect and boot. Returns a file to `require` at global scope, or null. */
    public static function boot(): ?string
    {
        $want = (string) (self::$req['driver'] ?? 'auto');
        try {
            self::$driver = PaddockTinkerDrivers::pick(self::$cwd, $want);
            $file = PaddockTinkerDrivers::boot(self::$driver, self::$cwd);
        } catch (\Throwable $e) {
            self::$booting = false;
            self::start();
            self::emitThrowable($e);
            self::$driver = null; // boot failed: the main flow stops here
            return null;
        }
        return $file;
    }

    public static function afterBoot(): void
    {
        self::$booting = false;
        // The framework may have installed its own handlers; ours own the stream.
        set_error_handler([self::class, 'errorHandler']);
        set_exception_handler([self::class, 'exceptionHandler']);
        try {
            self::$frameworkVersion = PaddockTinkerDrivers::version(self::$driver, self::$cwd);
        } catch (\Throwable) {
        }
        self::start();
        if (!function_exists('dump')) {
            PaddockTinkerDrivers::defineDump();
        }
        PaddockTinkerDrivers::installTaps(self::$driver);
        $ms = self::$opts['timeout_ms'];
        if ($ms > 0) {
            @set_time_limit((int) max(1, ceil($ms / 1000)));
        }
    }

    // ------------------------------------------------------------ REPL evaluation

    public static function plan(): array
    {
        $code = (string) (self::$req['code'] ?? '');
        return PaddockTinkerSplitter::plan($code, (bool) self::$opts['magic_comments']);
    }

    public static function stats(): array
    {
        return [hrtime(true), memory_get_usage(), self::$queries, self::$queryMs];
    }

    /** Prepare a chunk. Returns the code to eval, or null to skip it. */
    public static function before(array &$c): ?string
    {
        self::$curLine = $c['start'];
        switch ($c['kind']) {
            case 'ns':
                self::$ns = $c['ns'];
                self::$uses = [];
                self::rebuildPrefix();
                return null;
            case 'use':
                $u = trim($c['text']);
                if (!in_array($u, self::$uses, true)) {
                    self::$uses[] = $u;
                    self::rebuildPrefix();
                }
                return null;
            case 'skip':
                return null;
        }
        if (!empty($c['skipline'])) {
            return null;
        }
        $c['t0'] = self::stats();
        $pad = $c['pad'] > 1 ? str_repeat("\n", $c['pad'] - 1) : '';
        return self::$prefix . $pad . $c['code'];
    }

    private static function rebuildPrefix(): void
    {
        $p = '';
        if (self::$ns !== '') {
            $p .= 'namespace ' . self::$ns . '; ';
        }
        foreach (self::$uses as $u) {
            $p .= $u . ' ';
        }
        self::$prefix = $p;
    }

    /** After a chunk evaluated. Returns false to stop the run. */
    public static function after(array $c, $value): bool
    {
        $isExpr = $c['kind'] === 'expr' || $c['kind'] === 'return';
        $magic = $c['magic'] ?? [];
        $v = new PaddockTinkerValue(self::$opts);
        if ($isExpr) {
            $forced = in_array('?', $magic, true);
            if ($c['last'] || $forced || $value !== null || $c['kind'] === 'return') {
                $ev = ['t' => 'result', 'line' => $c['end'], 'value' => $v->node($value)];
                if (($c['expr'] ?? '') !== '') {
                    $ev['expr'] = $c['expr'];
                }
                self::emit($ev);
            }
            if (in_array('dump', $magic, true)) {
                self::emit(['t' => 'dump', 'line' => $c['end'], 'value' => $v->node($value)]);
            }
        }
        if ($magic) {
            self::magicStats($c, $magic);
        }
        return $c['kind'] !== 'return';
    }

    private static function magicStats(array $c, array $magic): void
    {
        [$t0, $m0, $q0, $qms0] = $c['t0'];
        $v = new PaddockTinkerValue(self::$opts);
        if (in_array('time', $magic, true)) {
            $ms = round((hrtime(true) - $t0) / 1e6, 2);
            self::emit(['t' => 'result', 'line' => $c['end'], 'value' => $v->node($ms . ' ms'), 'expr' => 'time', 'magic' => 'time', 'ms' => $ms]);
        }
        if (in_array('queries', $magic, true)) {
            $n = self::$queries - $q0;
            $ms = round(self::$queryMs - $qms0, 2);
            self::emit(['t' => 'result', 'line' => $c['end'], 'value' => $v->node($n . ' ' . ($n === 1 ? 'query' : 'queries') . ', ' . $ms . ' ms'), 'expr' => 'queries', 'magic' => 'queries', 'count' => $n, 'ms' => $ms]);
        }
        if (in_array('memory', $magic, true)) {
            $used = memory_get_usage();
            $peak = memory_get_peak_usage();
            self::emit(['t' => 'result', 'line' => $c['end'], 'value' => $v->node(self::bytes($used) . ' (peak ' . self::bytes($peak) . ')'), 'expr' => 'memory', 'magic' => 'memory', 'bytes' => $used, 'peak' => $peak, 'delta' => $used - $c['t0'][1]]);
        }
    }

    public static function bytes(int $b): string
    {
        $u = ['B', 'KB', 'MB', 'GB'];
        $i = 0;
        $f = (float) $b;
        while ($f >= 1024 && $i < 3) {
            $f /= 1024;
            $i++;
        }
        return ($i === 0 ? (string) $b : number_format($f, 1)) . ' ' . $u[$i];
    }

    public static function fail(\Throwable $e): void
    {
        self::emitThrowable($e);
    }
}

/** Value -> tagged value node (docs/tinker-protocol.md §3.1). */
final class PaddockTinkerValue
{
    private $maxDepth;
    private $maxItems;
    private $maxString;
    private $budget;

    public function __construct(array $o)
    {
        $this->maxDepth = $o['max_depth'] ?? 6;
        $this->maxItems = $o['max_items'] ?? 200;
        $this->maxString = $o['max_string'] ?? 20000;
        $this->budget = $o['max_nodes'] ?? 20000;
    }

    public function node($v, int $depth = 0, array &$path = []): array
    {
        $this->budget--;
        if ($v === null) {
            return ['k' => 'null'];
        }
        if (is_bool($v)) {
            return ['k' => 'bool', 'v' => $v];
        }
        if (is_int($v)) {
            $n = ['k' => 'int', 'v' => $v];
            if ($v > 9007199254740991 || $v < -9007199254740991) {
                $n['s'] = (string) $v;
            }
            return $n;
        }
        if (is_float($v)) {
            if (is_nan($v) || is_infinite($v)) {
                return ['k' => 'float', 'v' => null, 'repr' => is_nan($v) ? 'NAN' : ($v > 0 ? 'INF' : '-INF')];
            }
            return ['k' => 'float', 'v' => $v];
        }
        if (is_string($v)) {
            return $this->str($v);
        }
        if (is_array($v)) {
            return $this->arr($v, $depth, $path);
        }
        if (is_resource($v)) {
            return ['k' => 'resource', 'type' => get_resource_type($v), 'id' => get_resource_id($v)];
        }
        if (is_object($v)) {
            try {
                return $this->obj($v, $depth, $path);
            } catch (\Throwable $e) {
                return ['k' => 'object', 'class' => get_class($v), 'id' => '#' . spl_object_id($v), 'props' => [], 'truncated' => true];
            }
        }
        if (gettype($v) === 'resource (closed)') {
            return ['k' => 'resource', 'type' => 'closed'];
        }
        return ['k' => 'string', 'v' => gettype($v), 'len' => 0, 'truncated' => false, 'binary' => false];
    }

    public function str(string $v): array
    {
        $len = strlen($v);
        $utf8 = $len === 0 || preg_match('//u', $v) === 1;
        $cut = $len > $this->maxString;
        if (!$utf8) {
            $slice = $cut ? substr($v, 0, $this->maxString) : $v;
            return ['k' => 'string', 'v' => base64_encode($slice), 'len' => $len, 'truncated' => $cut, 'binary' => true, 'encoding' => 'base64'];
        }
        if ($cut) {
            $v = substr($v, 0, $this->maxString);
            for ($i = 0; $i < 4 && $v !== '' && preg_match('//u', $v) !== 1; $i++) {
                $v = substr($v, 0, -1);
            }
        }
        return ['k' => 'string', 'v' => $v, 'len' => $len, 'truncated' => $cut, 'binary' => false];
    }

    private function arr(array $v, int $depth, array &$path): array
    {
        $len = count($v);
        if ($depth > $this->maxDepth) {
            return ['k' => 'depth', 'class' => 'array', 'len' => $len];
        }
        $list = true;
        $i = 0;
        foreach ($v as $k => $_) {
            if ($k !== $i++) {
                $list = false;
                break;
            }
        }
        $items = [];
        $truncated = false;
        foreach ($v as $k => $val) {
            if (count($items) >= $this->maxItems || $this->budget <= 0) {
                $truncated = true;
                break;
            }
            $items[] = ['key' => $k, 'value' => $this->node($val, $depth + 1, $path)];
        }
        return ['k' => 'array', 'len' => $len, 'list' => $list, 'items' => $items, 'truncated' => $truncated];
    }

    private function obj(object $v, int $depth, array &$path): array
    {
        $class = get_class($v);
        $id = '#' . spl_object_id($v);

        if ($v instanceof \Closure) {
            $n = ['k' => 'closure'];
            try {
                $r = new \ReflectionFunction($v);
                $n['file'] = PaddockTinker::normFile((string) $r->getFileName());
                $n['line'] = (int) $r->getStartLine();
            } catch (\Throwable) {
            }
            return $n;
        }
        if (interface_exists('UnitEnum', false) && $v instanceof \UnitEnum) {
            $n = ['k' => 'enum', 'class' => $class, 'case' => $v->name];
            if ($v instanceof \BackedEnum) {
                $n['value'] = $v->value;
            }
            return $n;
        }
        if ($v instanceof \DateTimeInterface) {
            $n = ['k' => 'datetime', 'class' => $class, 'iso' => $v->format('c')];
            $n['human'] = $this->human($v);
            return $n;
        }
        if ($v instanceof \Illuminate\Support\Stringable) {
            return $this->str((string) $v) + ['class' => $class];
        }
        if (isset($path[$id])) {
            return ['k' => 'recursion', 'ref' => $id];
        }
        $html = $this->html($v);
        if ($html !== null) {
            return ['k' => 'html', 'v' => $html, 'class' => $class];
        }
        if ($depth > $this->maxDepth) {
            return ['k' => 'depth', 'class' => $class];
        }

        $path[$id] = true;
        try {
            if ($v instanceof \Illuminate\Database\Eloquent\Model) {
                return $this->model($v, $class, $depth, $path);
            }
            if ($v instanceof \Illuminate\Support\Collection) {
                $all = $v->all();
                $items = [];
                $truncated = false;
                foreach ($all as $item) {
                    if (count($items) >= $this->maxItems || $this->budget <= 0) {
                        $truncated = true;
                        break;
                    }
                    $items[] = $this->node($item, $depth + 1, $path);
                }
                return ['k' => 'collection', 'class' => $class, 'len' => count($all), 'items' => $items, 'truncated' => $truncated];
            }
            $props = [];
            $truncated = false;
            $source = null;
            if ($v instanceof \Illuminate\Contracts\Support\Arrayable && !($v instanceof \Illuminate\Database\Eloquent\Model)) {
                try {
                    $source = $v->toArray();
                } catch (\Throwable) {
                    $source = null;
                }
            }
            if (is_array($source)) {
                foreach ($source as $name => $val) {
                    if (count($props) >= $this->maxItems || $this->budget <= 0) {
                        $truncated = true;
                        break;
                    }
                    $props[] = ['name' => (string) $name, 'vis' => 'public', 'value' => $this->node($val, $depth + 1, $path)];
                }
            } else {
                $isThrowable = $v instanceof \Throwable;
                foreach ((array) $v as $key => $val) {
                    $vis = 'public';
                    $name = $key;
                    if (is_string($key) && $key !== '' && $key[0] === "\0") {
                        $p = strpos($key, "\0", 1);
                        $vis = $key[1] === '*' ? 'protected' : 'private';
                        $name = substr($key, $p + 1);
                    }
                    if ($isThrowable && ($name === 'trace' || $name === 'string')) {
                        continue;
                    }
                    if (count($props) >= $this->maxItems || $this->budget <= 0) {
                        $truncated = true;
                        break;
                    }
                    $props[] = ['name' => (string) $name, 'vis' => $vis, 'value' => $this->node($val, $depth + 1, $path)];
                }
            }
            return ['k' => 'object', 'class' => $class, 'id' => $id, 'props' => $props, 'truncated' => $truncated];
        } finally {
            unset($path[$id]);
        }
    }

    private function model($v, string $class, int $depth, array &$path): array
    {
        $attrs = new \stdClass();
        $n = 0;
        $truncated = false;
        foreach ($v->getAttributes() as $k => $val) {
            if ($n++ >= $this->maxItems) {
                $truncated = true;
                break;
            }
            $attrs->{(string) $k} = $this->node($val, $depth + 1, $path);
        }
        $rels = new \stdClass();
        foreach ($v->getRelations() as $k => $val) {
            $rels->{(string) $k} = $this->node($val, $depth + 1, $path);
        }
        $dirty = [];
        try {
            $dirty = array_map('strval', array_keys($v->getDirty()));
        } catch (\Throwable) {
        }
        $table = '';
        try {
            $table = (string) $v->getTable();
        } catch (\Throwable) {
        }
        $node = ['k' => 'model', 'class' => $class, 'id' => '#' . spl_object_id($v), 'table' => $table, 'attributes' => $attrs, 'relations' => $rels, 'dirty' => $dirty, 'exists' => (bool) $v->exists, 'truncated' => $truncated];
        try {
            $key = $v->getKey();
            if (is_scalar($key)) {
                $node['key'] = $key;
            }
        } catch (\Throwable) {
        }
        return $node;
    }

    private function html(object $v): ?string
    {
        try {
            $s = null;
            if ($v instanceof \Illuminate\Contracts\View\View || $v instanceof \Illuminate\Mail\Mailable) {
                $s = $v->render();
            } elseif ($v instanceof \Illuminate\Contracts\Support\Htmlable) {
                $s = $v->toHtml();
            } elseif ($v instanceof \Symfony\Component\HttpFoundation\Response
                && !($v instanceof \Symfony\Component\HttpFoundation\JsonResponse)
                && !($v instanceof \Symfony\Component\HttpFoundation\BinaryFileResponse)
                && !($v instanceof \Symfony\Component\HttpFoundation\StreamedResponse)) {
                $s = $v->getContent();
            }
            if (!is_string($s)) {
                return null;
            }
            return strlen($s) > $this->maxString * 4 ? substr($s, 0, $this->maxString * 4) : $s;
        } catch (\Throwable) {
            return null;
        }
    }

    private function human(\DateTimeInterface $d): string
    {
        try {
            if (method_exists($d, 'diffForHumans')) {
                return (string) $d->diffForHumans();
            }
        } catch (\Throwable) {
        }
        $diff = time() - $d->getTimestamp();
        $future = $diff < 0;
        $s = abs($diff);
        $units = [['year', 31536000], ['month', 2592000], ['day', 86400], ['hour', 3600], ['minute', 60], ['second', 1]];
        foreach ($units as [$name, $secs]) {
            if ($s >= $secs || $name === 'second') {
                $n = intdiv($s, $secs);
                $label = $n . ' ' . $name . ($n === 1 ? '' : 's');
                return $future ? "in $label" : "$label ago";
            }
        }
        return '';
    }

    /** JSON-safe plain copy for places the protocol keeps untyped (bindings, log context). */
    public static function plain($v, int $depth = 0)
    {
        if ($v === null || is_bool($v) || is_int($v)) {
            return $v;
        }
        if (is_float($v)) {
            return is_nan($v) || is_infinite($v) ? (string) $v : $v;
        }
        if (is_string($v)) {
            if (preg_match('//u', $v) !== 1) {
                return '[binary ' . strlen($v) . ' bytes]';
            }
            return strlen($v) > 2000 ? substr($v, 0, 2000) . '…' : $v;
        }
        if ($v instanceof \DateTimeInterface) {
            return $v->format('Y-m-d H:i:s');
        }
        if ($v instanceof \Throwable) {
            return get_class($v) . ': ' . $v->getMessage();
        }
        if (is_array($v)) {
            if ($depth >= 3) {
                return '[array]';
            }
            $out = [];
            foreach ($v as $k => $x) {
                if (count($out) >= 50) {
                    break;
                }
                $out[$k] = self::plain($x, $depth + 1);
            }
            return $out;
        }
        if (is_object($v)) {
            if ($v instanceof \Stringable) {
                try {
                    return (string) $v;
                } catch (\Throwable) {
                }
            }
            if ($v instanceof \BackedEnum) {
                return $v->value;
            }
            return get_class($v);
        }
        return gettype($v);
    }
}

/** Splits a snippet into top-level statements and classifies them. */
final class PaddockTinkerSplitter
{
    private static function tokens(string $src, bool $lenient = false): array
    {
        $out = [];
        $line = 1;
        foreach (token_get_all($src, $lenient ? 0 : TOKEN_PARSE) as $t) {
            if (is_array($t)) {
                $out[] = ['id' => $t[0], 'text' => $t[1], 'line' => $t[2]];
                $line = $t[2] + substr_count($t[1], "\n");
            } else {
                $out[] = ['id' => $t, 'text' => $t, 'line' => $line];
            }
        }
        return $out;
    }

    private static function insignificant($t): bool
    {
        return $t['id'] === T_WHITESPACE || $t['id'] === T_COMMENT || $t['id'] === T_DOC_COMMENT;
    }

    public static function plan(string $code, bool $magic, bool $lenient = false): array
    {
        if (!function_exists('token_get_all')) {
            return [['kind' => 'stmt', 'start' => 1, 'end' => 1, 'code' => $code, 'text' => $code, 'last' => true, 'magic' => []]];
        }
        $code = preg_replace('/^\s*<\?php\b/i', '', $code, 1) ?? $code;
        $src = '<?php ' . $code;
        try {
            $tokens = self::tokens($src, $lenient);
        } catch (\ParseError $first) {
            // Allow a final statement without its semicolon, as Tinker does.
            try {
                $tokens = self::tokens($src . "\n;");
                $tokens[count($tokens) - 1]['syn'] = true;
            } catch (\ParseError) {
                throw $first;
            }
        }
        // Magic-comment lines.
        $marks = [];
        if ($magic) {
            foreach ($tokens as $t) {
                if ($t['id'] === T_COMMENT && preg_match('~^//\s*(\?|dump|time|queries|memory|!)\s*$~i', $t['text'], $m)) {
                    $marks[$t['line']][] = strtolower($m[1]);
                }
            }
        }
        $chunks = self::split($tokens);
        $plan = [];
        foreach ($chunks as $toks) {
            $c = self::classify($toks, $marks);
            if ($c !== null) {
                $plan[] = $c;
            }
        }
        if ($plan) {
            $plan[count($plan) - 1]['last'] = true;
        }
        return $plan;
    }

    private static function split(array $tokens): array
    {
        $chunks = [];
        $cur = [];
        $depth = 0;
        $n = count($tokens);
        $open = [T_CURLY_OPEN, T_DOLLAR_OPEN_CURLY_BRACES, T_ATTRIBUTE];
        for ($i = 0; $i < $n; $i++) {
            $t = $tokens[$i];
            if ($i === 0 && $t['id'] === T_OPEN_TAG) {
                continue;
            }
            $cur[] = $t;
            $id = $t['id'];
            if ($id === '(' || $id === '[' || $id === '{' || in_array($id, $open, true)) {
                $depth++;
            } elseif ($id === ')' || $id === ']' || $id === '}') {
                $depth--;
            }
            if ($depth !== 0) {
                continue;
            }
            $boundary = false;
            if ($id === ';' || $id === T_CLOSE_TAG) {
                $boundary = true;
            } elseif ($id === '}') {
                $next = null;
                for ($j = $i + 1; $j < $n; $j++) {
                    if (!self::insignificant($tokens[$j])) {
                        $next = $tokens[$j]['id'];
                        break;
                    }
                }
                $first = null;
                foreach ($cur as $x) {
                    if (!self::insignificant($x)) {
                        $first = $x['id'];
                        break;
                    }
                }
                if ($next === T_ELSE || $next === T_ELSEIF || $next === T_CATCH || $next === T_FINALLY) {
                    $boundary = false;
                } elseif ($next === T_WHILE && $first === T_DO) {
                    $boundary = false;
                } else {
                    $text = '';
                    foreach ($cur as $x) {
                        $text .= $x['text'];
                    }
                    try {
                        token_get_all('<?php ' . $text, TOKEN_PARSE);
                        $boundary = true;
                    } catch (\ParseError) {
                        $boundary = false;
                    }
                }
            }
            if ($boundary) {
                $chunks[] = $cur;
                $cur = [];
            }
        }
        if ($cur) {
            $chunks[] = $cur;
        }
        return $chunks;
    }

    private static function classify(array $toks, array $marks): ?array
    {
        $sig = [];
        foreach ($toks as $idx => $t) {
            if (!self::insignificant($t)) {
                $sig[] = $idx;
            }
        }
        if (!$sig) {
            return null;
        }
        $f = $toks[$sig[0]];
        $s = isset($sig[1]) ? $toks[$sig[1]] : null;
        $lastIdx = end($sig);
        $text = '';
        foreach ($toks as $t) {
            $text .= $t['text'];
        }
        $pad = $toks[0]['line'];
        $start = $f['line'];
        $endTok = $toks[$lastIdx];
        $endIdx = $lastIdx;
        while (!empty($toks[$endIdx]['syn']) && $endIdx > 0) {
            $endIdx--;
            while ($endIdx > 0 && self::insignificant($toks[$endIdx])) {
                $endIdx--;
            }
        }
        $end = $toks[$endIdx]['line'] + substr_count($toks[$endIdx]['text'], "\n");
        $c = ['kind' => 'stmt', 'pad' => $pad, 'start' => $start, 'end' => $end, 'text' => $text, 'code' => $text, 'last' => false, 'magic' => []];
        $fid = $f['id'];

        $stmtIds = [T_IF, T_ELSE, T_ELSEIF, T_FOR, T_FOREACH, T_WHILE, T_DO, T_SWITCH, T_TRY, T_ECHO, T_CONST, T_GLOBAL, T_UNSET, T_GOTO, T_BREAK, T_CONTINUE, T_INLINE_HTML, T_THROW, T_EXIT, T_PRINT, T_CLASS, T_ABSTRACT, T_FINAL, T_INTERFACE, T_TRAIT, T_ATTRIBUTE, '{'];
        if (defined('T_ENUM') && $fid === T_ENUM && $s && $s['id'] === T_STRING) {
            $stmtIds[] = T_ENUM;
        }
        if (defined('T_READONLY') && $fid === T_READONLY) {
            $stmtIds[] = T_READONLY;
        }

        if ($fid === T_DECLARE) {
            $c['kind'] = 'skip';
        } elseif ($fid === T_NAMESPACE && $s && $s['id'] !== '{' && $s['id'] !== T_NS_SEPARATOR) {
            $braced = false;
            $name = '';
            foreach ($sig as $k => $idx) {
                if ($k === 0) {
                    continue;
                }
                $x = $toks[$idx];
                if ($x['id'] === '{') {
                    $braced = true;
                    break;
                }
                if ($x['id'] !== ';') {
                    $name .= $x['text'];
                }
            }
            if ($braced) {
                $c['kind'] = 'stmt';
            } else {
                $c['kind'] = 'ns';
                $c['ns'] = trim($name);
            }
        } elseif ($fid === T_USE) {
            $c['kind'] = 'use';
        } elseif ($fid === T_RETURN) {
            $c['kind'] = 'return';
            $c['expr'] = self::exprText($toks, array_slice($sig, 1), $lastIdx);
        } elseif ($fid === T_FUNCTION) {
            $isClosure = $s && ($s['id'] === '(' || ($s['id'] === '&' && isset($sig[2]) && $toks[$sig[2]]['id'] === '('));
            $c['kind'] = $isClosure ? 'expr' : 'stmt';
            $c['decl'] = !$isClosure;
        } elseif ($fid === T_STATIC) {
            $isExpr = $s && ($s['id'] === T_DOUBLE_COLON || $s['id'] === T_FUNCTION || $s['id'] === T_FN);
            $c['kind'] = $isExpr ? 'expr' : 'stmt';
        } elseif (in_array($fid, $stmtIds, true)) {
            $c['kind'] = 'stmt';
            $c['decl'] = in_array($fid, [T_CLASS, T_ABSTRACT, T_FINAL, T_INTERFACE, T_TRAIT, T_ATTRIBUTE], true)
                || (defined('T_ENUM') && $fid === T_ENUM)
                || (defined('T_READONLY') && $fid === T_READONLY);
        } else {
            $c['kind'] = 'expr';
        }

        if ($c['kind'] === 'expr') {
            if ($endTok['id'] !== ';') {
                $c['kind'] = 'stmt';
            } else {
                $pre = '';
                for ($k = 0; $k < $sig[0]; $k++) {
                    $pre .= $toks[$k]['text'];
                }
                $body = '';
                for ($k = $sig[0]; $k < count($toks); $k++) {
                    $body .= $toks[$k]['text'];
                }
                $c['code'] = $pre . 'return ' . $body;
                $c['expr'] = self::exprText($toks, $sig, $lastIdx);
            }
        }

        // Magic comments on this statement's first or last line.
        if ($marks) {
            $m = array_merge($marks[$start] ?? [], $marks[$end] ?? []);
            if (in_array('!', $m, true)) {
                $c['skipline'] = true;
            }
            $c['magic'] = array_values(array_unique(array_diff($m, ['!'])));
        }
        return $c;
    }

    private static function exprText(array $toks, array $sig, int $lastIdx): string
    {
        if (!$sig) {
            return '';
        }
        $s = '';
        $to = $toks[$lastIdx]['id'] === ';' ? $lastIdx - 1 : $lastIdx;
        while ($to > $sig[0] && self::insignificant($toks[$to])) {
            $to--;
        }
        for ($k = $sig[0]; $k <= $to; $k++) {
            $s .= $toks[$k]['text'];
        }
        $s = trim($s);
        return strlen($s) > 500 ? substr($s, 0, 500) : $s;
    }
}

/** Framework detection, boot and taps. */
final class PaddockTinkerDrivers
{
    public static function table(): array
    {
        return [
            ['id' => 'custom', 'label' => 'Custom driver (paddock-tinker-driver.php)'],
            ['id' => 'statamic', 'label' => 'Statamic'],
            ['id' => 'october', 'label' => 'October / Winter CMS'],
            ['id' => 'laravel', 'label' => 'Laravel / Laravel Zero / Lumen'],
            ['id' => 'craft', 'label' => 'Craft CMS'],
            ['id' => 'magento2', 'label' => 'Magento 2'],
            ['id' => 'drupal8', 'label' => 'Drupal 8+'],
            ['id' => 'typo3', 'label' => 'TYPO3'],
            ['id' => 'prestashop', 'label' => 'PrestaShop'],
            ['id' => 'moodle', 'label' => 'Moodle'],
            ['id' => 'wordpress', 'label' => 'WordPress'],
            ['id' => 'symfony', 'label' => 'Symfony'],
            ['id' => 'kirby', 'label' => 'Kirby'],
            ['id' => 'composer', 'label' => 'Composer project'],
            ['id' => 'plain', 'label' => 'Plain PHP'],
        ];
    }

    private static function f(string $cwd, string $rel): bool
    {
        return is_file($cwd . '/' . $rel);
    }

    private static function d(string $cwd, string $rel): bool
    {
        return is_dir($cwd . '/' . $rel);
    }

    /** Custom driver definition from the project root, or null. */
    private static function customDef(string $cwd): ?array
    {
        $file = $cwd . '/paddock-tinker-driver.php';
        if (!is_file($file)) {
            return null;
        }
        $def = (static function ($__file) {
            return require $__file;
        })($file);
        return is_array($def) ? $def : null;
    }

    public static function detects(string $id, string $cwd): bool
    {
        switch ($id) {
            case 'custom':
                // Never executes the file and never wins auto-detection (see pick()).
                return false;
            case 'laravel':
                return self::f($cwd, 'bootstrap/app.php') && self::f($cwd, 'vendor/autoload.php')
                    && (self::d($cwd, 'vendor/laravel/framework') || self::d($cwd, 'vendor/laravel-zero/framework') || self::d($cwd, 'vendor/laravel/lumen-framework'));
            case 'statamic':
                return self::detects('laravel', $cwd) && self::d($cwd, 'vendor/statamic/cms');
            case 'october':
                return self::detects('laravel', $cwd) && (self::d($cwd, 'modules/system') || self::d($cwd, 'vendor/october/rain') || self::d($cwd, 'vendor/winter/storm'));
            case 'craft':
                return self::f($cwd, 'craft') && self::d($cwd, 'vendor/craftcms/cms');
            case 'magento2':
                return self::f($cwd, 'bin/magento') && self::f($cwd, 'app/bootstrap.php');
            case 'drupal8':
                return self::drupalRoot($cwd) !== null;
            case 'typo3':
                return self::d($cwd, 'vendor/typo3/cms-core') || self::d($cwd, 'typo3/sysext/core');
            case 'prestashop':
                return self::f($cwd, 'config/config.inc.php') && (self::f($cwd, 'classes/PrestaShopAutoload.php') || self::d($cwd, 'src/Core'));
            case 'moodle':
                return self::f($cwd, 'config.php') && self::f($cwd, 'lib/moodlelib.php');
            case 'wordpress':
                return self::wpLoad($cwd) !== null;
            case 'symfony':
                return self::f($cwd, 'bin/console') && self::d($cwd, 'vendor/symfony/framework-bundle') && self::f($cwd, 'vendor/autoload.php');
            case 'kirby':
                return self::f($cwd, 'kirby/bootstrap.php') || self::d($cwd, 'vendor/getkirby/cms');
            case 'composer':
                return self::f($cwd, 'vendor/autoload.php');
            case 'plain':
                return true;
        }
        return false;
    }

    private static function drupalRoot(string $cwd): ?string
    {
        foreach (['web', 'docroot', '.'] as $sub) {
            $root = $sub === '.' ? $cwd : $cwd . '/' . $sub;
            if (is_file($root . '/core/lib/Drupal.php')) {
                return $root;
            }
        }
        return null;
    }

    private static function wpLoad(string $cwd): ?string
    {
        foreach (['wp-load.php', 'web/wp/wp-load.php', 'wp/wp-load.php', 'public/wp/wp-load.php', 'public_html/wp-load.php'] as $rel) {
            if (is_file($cwd . '/' . $rel)) {
                return $cwd . '/' . $rel;
            }
        }
        return null;
    }

    /** @return array{id:string,label:string,def?:array} */
    public static function pick(string $cwd, string $want): array
    {
        $table = self::table();
        if ($want === 'custom') {
            if (PaddockTinker::$opts['custom_driver_trusted'] && is_file($cwd . '/paddock-tinker-driver.php')) {
                $d = $table[0];
                $d['def'] = self::customDef($cwd);
                return $d;
            }
            PaddockTinker::$pendingWarning = 'paddock-tinker-driver.php was not loaded: this project is not trusted (or the file changed since it was). Run `paddock tinker trust <site>` to approve it. Falling back to auto-detection.';
            $want = 'auto';
        }
        if ($want !== '' && $want !== 'auto') {
            foreach ($table as $d) {
                if ($d['id'] === $want) {
                    return $d;
                }
            }
            throw new \InvalidArgumentException("Unknown driver '$want'.");
        }
        foreach ($table as $d) {
            if ($d['id'] !== 'custom' && self::detects($d['id'], $cwd)) {
                return $d;
            }
        }
        return end($table);
    }

    /** Boot the app. May return a file the caller must `require` at global scope. */
    public static function boot(array $driver, string $cwd): ?string
    {
        switch ($driver['id']) {
            case 'custom':
                $def = $driver['def'] ?? null;
                if (!is_array($def) || !isset($def['boot'])) {
                    throw new \RuntimeException('paddock-tinker-driver.php must return [\'detect\' => fn, \'boot\' => fn].');
                }
                call_user_func($def['boot'], $cwd);
                return null;
            case 'laravel':
            case 'statamic':
            case 'october':
                self::bootLaravel($cwd);
                return null;
            case 'craft':
                return self::bootCraft($cwd);
            case 'magento2':
                self::bootMagento($cwd);
                return null;
            case 'drupal8':
                self::bootDrupal($cwd);
                return null;
            case 'typo3':
                self::bootTypo3($cwd);
                return null;
            case 'prestashop':
                $_SERVER['REQUEST_URI'] = $_SERVER['REQUEST_URI'] ?? '/';
                $_SERVER['HTTP_HOST'] = $_SERVER['HTTP_HOST'] ?? 'localhost';
                return $cwd . '/config/config.inc.php';
            case 'moodle':
                if (!defined('CLI_SCRIPT')) {
                    define('CLI_SCRIPT', true);
                }
                return $cwd . '/config.php';
            case 'wordpress':
                if (!defined('WP_USE_THEMES')) {
                    define('WP_USE_THEMES', false);
                }
                $_SERVER['HTTP_HOST'] = $_SERVER['HTTP_HOST'] ?? (parse_url((string) getenv('WP_HOME'), PHP_URL_HOST) ?: 'localhost');
                $_SERVER['REQUEST_METHOD'] = $_SERVER['REQUEST_METHOD'] ?? 'GET';
                $_SERVER['REQUEST_URI'] = $_SERVER['REQUEST_URI'] ?? '/';
                $_SERVER['SERVER_NAME'] = $_SERVER['SERVER_NAME'] ?? $_SERVER['HTTP_HOST'];
                return self::wpLoad($cwd);
            case 'symfony':
                self::bootSymfony($cwd);
                return null;
            case 'kirby':
                self::bootKirby($cwd);
                return null;
            case 'composer':
                require_once $cwd . '/vendor/autoload.php';
                return null;
        }
        return null;
    }

    public static function version(?array $driver, string $cwd): ?string
    {
        if (!$driver) {
            return null;
        }
        switch ($driver['id']) {
            case 'laravel':
            case 'statamic':
            case 'october':
                $app = $GLOBALS['app'] ?? null;
                if (is_object($app) && method_exists($app, 'version')) {
                    return (string) $app->version();
                }
                return null;
            case 'wordpress':
                return isset($GLOBALS['wp_version']) ? (string) $GLOBALS['wp_version'] : null;
            case 'symfony':
                return class_exists('Symfony\Component\HttpKernel\Kernel', false) ? \Symfony\Component\HttpKernel\Kernel::VERSION : null;
            case 'craft':
                return class_exists('Craft', false) && isset(\Craft::$app) ? (string) \Craft::$app->getVersion() : null;
            case 'drupal8':
                return class_exists('Drupal', false) ? \Drupal::VERSION : null;
            case 'magento2':
                return null;
            case 'moodle':
                return isset($GLOBALS['CFG']->release) ? (string) $GLOBALS['CFG']->release : null;
        }
        return null;
    }

    private static function bootLaravel(string $cwd): void
    {
        require_once $cwd . '/vendor/autoload.php';
        $app = require $cwd . '/bootstrap/app.php';
        $GLOBALS['app'] = $app;
        if (interface_exists('Illuminate\Contracts\Console\Kernel') && $app instanceof \Illuminate\Contracts\Foundation\Application) {
            $app->make(\Illuminate\Contracts\Console\Kernel::class)->bootstrap();
        } elseif (method_exists($app, 'boot')) {
            $app->boot(); // Lumen
        }
        // Resolve unqualified class names against the app's models and the facades.
        $ns = 'App';
        if (method_exists($app, 'getNamespace')) {
            try {
                $ns = rtrim((string) $app->getNamespace(), '\\');
            } catch (\Throwable) {
            }
        }
        spl_autoload_register(static function ($name) use ($ns) {
            if (str_contains($name, '\\') || $name === '' || !ctype_upper($name[0])) {
                return;
            }
            $cands = [$ns . '\\Models\\' . $name, $ns . '\\' . $name, 'Illuminate\\Support\\Facades\\' . $name];
            if (in_array($name, ['Str', 'Arr', 'Collection', 'Carbon', 'Number', 'Fluent', 'Stringable', 'Js', 'Lottery', 'Sleep', 'Uri', 'Benchmark', 'Env'], true)) {
                $cands[] = 'Illuminate\\Support\\' . $name;
            }
            if ($name === 'Carbon') {
                $cands[] = 'Carbon\\Carbon';
            }
            foreach ($cands as $c) {
                if (class_exists($c) || interface_exists($c)) {
                    class_alias($c, $name);
                    return;
                }
            }
        }, true, false);
    }

    private static function bootCraft(string $cwd): string
    {
        foreach (['CRAFT_BASE_PATH' => $cwd, 'CRAFT_VENDOR_PATH' => $cwd . '/vendor'] as $k => $v) {
            if (!defined($k)) {
                define($k, $v);
            }
        }
        require_once $cwd . '/vendor/autoload.php';
        if (class_exists('Dotenv\Dotenv') && method_exists('Dotenv\Dotenv', 'createUnsafeMutable')) {
            \Dotenv\Dotenv::createUnsafeMutable($cwd)->safeLoad();
        }
        $file = $cwd . '/vendor/craftcms/cms/bootstrap/console.php';
        // bootstrap/console.php returns the app; requiring it at global scope boots Craft.
        return $file;
    }

    private static function bootMagento(string $cwd): void
    {
        require_once $cwd . '/app/bootstrap.php';
        $bootstrap = \Magento\Framework\App\Bootstrap::create(BP, $_SERVER);
        $om = $bootstrap->getObjectManager();
        try {
            $om->get(\Magento\Framework\App\State::class)->setAreaCode('adminhtml');
        } catch (\Throwable) {
        }
        $GLOBALS['objectManager'] = $om;
    }

    private static function bootDrupal(string $cwd): void
    {
        $root = self::drupalRoot($cwd);
        $autoload = null;
        foreach ([$cwd . '/vendor/autoload.php', $root . '/../vendor/autoload.php', $root . '/vendor/autoload.php'] as $a) {
            if (is_file($a)) {
                $autoload = $a;
                break;
            }
        }
        if ($autoload === null) {
            throw new \RuntimeException('Drupal: vendor/autoload.php not found.');
        }
        $loader = require $autoload;
        chdir($root);
        $_SERVER['HTTP_HOST'] = $_SERVER['HTTP_HOST'] ?? 'localhost';
        $_SERVER['REQUEST_URI'] = $_SERVER['REQUEST_URI'] ?? '/';
        $_SERVER['REMOTE_ADDR'] = $_SERVER['REMOTE_ADDR'] ?? '127.0.0.1';
        $_SERVER['SCRIPT_NAME'] = $_SERVER['SCRIPT_NAME'] ?? '/index.php';
        $request = \Symfony\Component\HttpFoundation\Request::createFromGlobals();
        $kernel = \Drupal\Core\DrupalKernel::createFromRequest($request, $loader, 'prod');
        $kernel->boot();
        $kernel->preHandle($request);
        $GLOBALS['kernel'] = $kernel;
    }

    private static function bootTypo3(string $cwd): void
    {
        $loader = require $cwd . '/vendor/autoload.php';
        if (!defined('TYPO3_REQUESTTYPE')) {
            \TYPO3\CMS\Core\Core\SystemEnvironmentBuilder::run(0, \TYPO3\CMS\Core\Core\SystemEnvironmentBuilder::REQUESTTYPE_CLI);
        }
        \TYPO3\CMS\Core\Core\Bootstrap::init($loader);
    }

    private static function bootSymfony(string $cwd): void
    {
        require_once $cwd . '/vendor/autoload.php';
        if (class_exists('Symfony\Component\Dotenv\Dotenv') && is_file($cwd . '/.env')) {
            $d = new \Symfony\Component\Dotenv\Dotenv();
            if (method_exists($d, 'bootEnv')) {
                $d->bootEnv($cwd . '/.env');
            } else {
                $d->load($cwd . '/.env');
            }
        }
        $class = null;
        foreach (['App\\Kernel'] as $c) {
            if (class_exists($c)) {
                $class = $c;
            }
        }
        if ($class === null && is_file($cwd . '/src/Kernel.php')) {
            $src = (string) file_get_contents($cwd . '/src/Kernel.php');
            if (preg_match('/^namespace\s+([^;]+);/m', $src, $m) && preg_match('/class\s+(\w+)/', $src, $k)) {
                $class = $m[1] . '\\' . $k[1];
            }
        }
        if ($class === null || !class_exists($class)) {
            throw new \RuntimeException('Symfony: could not find the Kernel class.');
        }
        $env = $_SERVER['APP_ENV'] ?? $_ENV['APP_ENV'] ?? 'dev';
        $debug = (bool) ($_SERVER['APP_DEBUG'] ?? ($env !== 'prod'));
        $kernel = new $class($env, $debug);
        $kernel->boot();
        $GLOBALS['kernel'] = $kernel;
        $GLOBALS['container'] = $kernel->getContainer();
    }

    private static function bootKirby(string $cwd): void
    {
        if (is_file($cwd . '/kirby/bootstrap.php')) {
            require_once $cwd . '/kirby/bootstrap.php';
        } else {
            require_once $cwd . '/vendor/autoload.php';
        }
        $GLOBALS['kirby'] = new \Kirby();
    }

    // ------------------------------------------------------------ taps

    public static function defineDump(): void
    {
        // symfony/var-dumper's dump()/dd() exist in most apps; provide minimal ones otherwise.
        if (!function_exists('dump')) {
            eval('function dump(...$vars) { foreach ($vars as $v) { PaddockTinkerDrivers::dumpValue($v); } return $vars[0] ?? null; }');
        }
        if (!function_exists('dd')) {
            eval('function dd(...$vars) { foreach ($vars as $v) { PaddockTinkerDrivers::dumpValue($v); } exit(1); }');
        }
    }

    public static function dumpValue($v): void
    {
        $val = new PaddockTinkerValue(PaddockTinker::$opts);
        PaddockTinker::emit(['t' => 'dump', 'line' => PaddockTinker::userLine(), 'value' => $val->node($v)]);
    }

    public static function installTaps(?array $driver): void
    {
        // dump()/dd() through Symfony VarDumper become `dump` events.
        if (class_exists('Symfony\Component\VarDumper\VarDumper')) {
            try {
                \Symfony\Component\VarDumper\VarDumper::setHandler(static function ($var) {
                    PaddockTinkerDrivers::dumpValue($var);
                });
            } catch (\Throwable) {
            }
        }
        $app = $GLOBALS['app'] ?? null;
        if (!$driver || !in_array($driver['id'], ['laravel', 'statamic', 'october'], true) || !is_object($app)) {
            return;
        }
        $opts = PaddockTinker::$opts;
        try {
            if ($opts['trace_queries'] && $app->bound('db')) {
                $app['db']->listen(static function ($q) {
                    PaddockTinker::$queries++;
                    PaddockTinker::$queryMs += (float) $q->time;
                    PaddockTinker::emit([
                        't' => 'query',
                        'sql' => (string) $q->sql,
                        'bindings' => array_values(array_map(['PaddockTinkerValue', 'plain'], (array) $q->bindings)),
                        'ms' => round((float) $q->time, 2),
                        'connection' => (string) ($q->connectionName ?? ''),
                        'line' => PaddockTinker::userLine(),
                    ]);
                });
            }
        } catch (\Throwable) {
        }
        try {
            if ($app->bound('config')) {
                $cfg = $app['config'];
                // Belt and braces: nothing may leave the machine.
                if ($cfg->has('mail.mailers.array')) {
                    $cfg->set('mail.default', 'array');
                }
            }
            if ($app->bound('events')) {
                $events = $app['events'];
                if (class_exists('Illuminate\Mail\Events\MessageSending')) {
                    $events->listen('Illuminate\Mail\Events\MessageSending', static function ($e) {
                        PaddockTinkerDrivers::captureMail($e);
                        return false; // halts sending
                    });
                }
                if (class_exists('Illuminate\Log\Events\MessageLogged')) {
                    $events->listen('Illuminate\Log\Events\MessageLogged', static function ($e) {
                        $ev = ['t' => 'log', 'level' => (string) $e->level, 'message' => (string) $e->message];
                        if (!empty($e->context)) {
                            $ev['context'] = PaddockTinkerValue::plain($e->context);
                        }
                        PaddockTinker::emit($ev);
                    });
                }
            }
        } catch (\Throwable) {
        }
        if ($opts['read_only']) {
            self::readOnly($app);
        }
    }

    private static function readOnly($app): void
    {
        try {
            $db = $app['db']->connection();
            $db->beginTransaction();
            PaddockTinker::$db = $db;
            if (method_exists($db, 'beforeExecuting')) {
                $db->beforeExecuting(static function ($query) {
                    if (preg_match('/^\s*(insert|update|delete|replace|create|alter|drop|truncate|rename|grant|revoke|merge|vacuum)\b/i', (string) $query)) {
                        throw new \RuntimeException('Paddock Tinker is in read-only mode: write statement blocked.');
                    }
                });
            }
        } catch (\Throwable $e) {
            PaddockTinker::emit(['t' => 'warning', 'severity' => 'warning', 'message' => 'read-only mode could not be enforced: ' . $e->getMessage(), 'file' => '', 'line' => 0]);
        }
    }

    public static function captureMail($e): void
    {
        $m = $e->message ?? null;
        if (!is_object($m)) {
            return;
        }
        $addr = static function ($list) {
            $out = [];
            foreach ((array) $list as $k => $a) {
                if (is_object($a) && method_exists($a, 'getAddress')) {
                    $out[] = $a->getAddress();
                } elseif (is_string($k)) {
                    $out[] = $k;
                } elseif (is_string($a)) {
                    $out[] = $a;
                }
            }
            return $out;
        };
        $ev = ['t' => 'mail', 'subject' => '', 'from' => '', 'to' => []];
        try {
            if (method_exists($m, 'getSubject')) {
                $ev['subject'] = (string) $m->getSubject();
            }
            $from = $addr($m->getFrom());
            $ev['from'] = $from[0] ?? '';
            $ev['to'] = $addr($m->getTo());
            if (method_exists($m, 'getHtmlBody')) {
                $h = $m->getHtmlBody();
                $t = $m->getTextBody();
                if ($h !== null) {
                    $ev['html'] = is_resource($h) ? (string) stream_get_contents($h) : (string) $h;
                }
                if ($t !== null) {
                    $ev['text'] = is_resource($t) ? (string) stream_get_contents($t) : (string) $t;
                }
            } elseif (method_exists($m, 'getBody')) { // Swift_Message
                $body = (string) $m->getBody();
                if (stripos((string) $m->getContentType(), 'html') !== false) {
                    $ev['html'] = $body;
                } else {
                    $ev['text'] = $body;
                }
            }
        } catch (\Throwable) {
        }
        $ev['line'] = PaddockTinker::userLine();
        PaddockTinker::emit($ev);
    }
}

/** `mode: complete` — reflection-based completions. */
final class PaddockTinkerComplete
{
    public static function run(): void
    {
        $code = (string) (PaddockTinker::$req['code'] ?? '');
        $cursor = (int) (PaddockTinker::$req['cursor'] ?? strlen($code));
        $cursor = max(0, min($cursor, strlen($code)));
        $before = substr($code, 0, $cursor);
        $items = [];
        $prefix = '';
        try {
            self::declare($before);
        } catch (\Throwable) {
        }
        try {
            [$items, $prefix] = self::complete($before);
        } catch (\Throwable $e) {
            if (getenv('PADDOCK_TINKER_DEBUG')) { fwrite(STDERR, $e . "\n"); }
        }
        $items = array_slice($items, 0, 300);
        PaddockTinker::emit(['t' => 'completions', 'prefix' => $prefix, 'items' => $items]);
    }

    /** Make classes and functions the snippet defines known, without running anything else. */
    private static function declare(string $code): void
    {
        foreach (PaddockTinkerSplitter::plan($code, false, true) as $c) {
            if ($c['kind'] === 'ns' || $c['kind'] === 'use') {
                PaddockTinker::before($c);
                continue;
            }
            if (empty($c['decl'])) {
                continue;
            }
            $src = PaddockTinker::before($c);
            if ($src === null) {
                continue;
            }
            try {
                eval($src); // declarations only, from the user's own snippet
            } catch (\Throwable) {
            }
        }
    }

    private static function uses(string $code): array
    {
        $map = [];
        if (preg_match_all('/(?:^|[;{}\s])use\s+([\\\\\w]+)(?:\s+as\s+(\w+))?\s*;/', $code, $m, PREG_SET_ORDER)) {
            foreach ($m as $x) {
                $full = ltrim($x[1], '\\');
                $alias = $x[2] ?? substr(strrchr('\\' . $full, '\\'), 1);
                $map[$alias] = $full;
            }
        }
        return $map;
    }

    private static function resolveClass(string $name, array $uses): ?string
    {
        $name = ltrim($name, '\\');
        $head = explode('\\', $name, 2);
        if (isset($uses[$head[0]])) {
            $name = $uses[$head[0]] . (isset($head[1]) ? '\\' . $head[1] : '');
        }
        if (class_exists($name) || interface_exists($name) || trait_exists($name) || (function_exists('enum_exists') && enum_exists($name))) {
            return $name;
        }
        return null;
    }

    private static function complete(string $before): array
    {
        $uses = self::uses($before);

        // Static access: Foo:: / \App\Foo::pre
        if (preg_match('/([\\\\\w]+)::\s*(\$?\w*)$/', $before, $m)) {
            $class = self::resolveClass($m[1], $uses);
            if ($class === null) {
                return [[], $m[2]];
            }
            return [self::members($class, $m[2], true), $m[2]];
        }
        // new Foo( : constructor signature
        if (preg_match('/\bnew\s+([\\\\\w]+)\s*\(\s*$/', $before, $m)) {
            $class = self::resolveClass($m[1], $uses);
            if ($class !== null) {
                try {
                    $ctor = (new \ReflectionClass($class))->getConstructor();
                    if ($ctor) {
                        return [[['label' => '__construct', 'kind' => 'method', 'detail' => self::signature($ctor), 'insert' => '']], ''];
                    }
                } catch (\Throwable) {
                }
            }
            return [[], ''];
        }
        // new Foo
        if (preg_match('/\bnew\s+([\\\\\w]*)$/', $before, $m)) {
            return [self::classes($m[1]), $m[1]];
        }
        // Instance access: $var->pre / $var?->pre / chain
        if (preg_match('/(.*?)(\?->|->)\s*(\w*)$/s', $before, $m)) {
            $class = self::receiverType($m[1], $uses);
            if ($class === null) {
                return [[], $m[3]];
            }
            return [self::members($class, $m[3], false), $m[3]];
        }
        // Bare identifier: classes and functions.
        if (preg_match('/([\\\\\w]+)$/', $before, $m) && !preg_match('/\$\w*$/', $before)) {
            $word = $m[1];
            $items = self::classes($word);
            if (!str_contains($word, '\\')) {
                $items = array_merge($items, self::functions($word));
            }
            return [$items, $word];
        }
        return [[], ''];
    }

    /** Static type inference for the expression left of `->` (no code from the snippet is run). */
    private static function receiverType(string $expr, array $uses): ?string
    {
        $expr = rtrim($expr);
        // $this, or a variable with an @var annotation / simple assignment earlier in the code.
        if (preg_match('/\$(\w+)$/', $expr, $m)) {
            $var = $m[1];
            $code = (string) (PaddockTinker::$req['code'] ?? '');
            if (preg_match('/@var\s+([\\\\\w|]+)\s+\$' . preg_quote($var, '/') . '\b/', $code, $a)) {
                return self::resolveClass(explode('|', $a[1])[0], $uses);
            }
            if (preg_match_all('/\$' . preg_quote($var, '/') . '\s*=\s*(.+?);/s', $code, $all)) {
                $rhs = end($all[1]);
                return self::receiverType($rhs, $uses);
            }
            return null;
        }
        // new Foo(...)
        if (preg_match('/^\(?\s*new\s+([\\\\\w]+)/', $expr, $m)) {
            return self::resolveClass($m[1], $uses);
        }
        // Foo::method(...) and Foo::query()->where(...)->first()
        if (preg_match('/^\(?\s*([\\\\\w]+)::(\w+)\s*\(.*\)\s*(.*)$/s', $expr, $m)) {
            $class = self::resolveClass($m[1], $uses);
            if ($class === null) {
                return null;
            }
            return self::chainType($class, $m[2], $m[3]);
        }
        if (preg_match('/^\s*(?:app|resolve)\s*\(\s*([\\\\\w]+)::class\s*\)$/', $expr, $m)) {
            return self::resolveClass($m[1], $uses);
        }
        return null;
    }

    private static function chainType(string $class, string $method, string $rest): ?string
    {
        $modelBase = 'Illuminate\Database\Eloquent\Model';
        $isModel = is_subclass_of($class, $modelBase);
        $type = $class;
        if ($isModel) {
            $type = self::eloquentReturn($class, $method);
        } elseif (method_exists($class, $method)) {
            try {
                $rt = (new \ReflectionMethod($class, $method))->getReturnType();
                if ($rt instanceof \ReflectionNamedType && !$rt->isBuiltin()) {
                    $name = $rt->getName();
                    $type = $name === 'self' || $name === 'static' ? $class : $name;
                } else {
                    return null;
                }
            } catch (\Throwable) {
                return null;
            }
        }
        // Walk simple `->method(...)` links.
        if (preg_match_all('/->\s*(\w+)\s*(?:\([^()]*(?:\([^()]*\)[^()]*)*\))?/', $rest, $links)) {
            foreach ($links[1] as $m) {
                if ($type === null) {
                    return null;
                }
                if (str_contains($type, 'Eloquent\Builder') || is_subclass_of($type, 'Illuminate\Database\Eloquent\Builder')) {
                    $type = in_array($m, ['first', 'find', 'firstOrFail', 'findOrFail', 'sole', 'firstOrNew', 'firstOrCreate', 'updateOrCreate', 'create'], true) ? $class : (in_array($m, ['get', 'all'], true) ? 'Illuminate\Database\Eloquent\Collection' : $type);
                }
            }
        }
        return $type;
    }

    private static function eloquentReturn(string $class, string $method): ?string
    {
        if (in_array($method, ['find', 'first', 'findOrFail', 'firstOrFail', 'create', 'firstOrCreate', 'updateOrCreate', 'make', 'sole', 'forceCreate'], true)) {
            return $class;
        }
        if (in_array($method, ['all', 'get'], true)) {
            return 'Illuminate\Database\Eloquent\Collection';
        }
        return 'Illuminate\Database\Eloquent\Builder';
    }

    private static function signature(\ReflectionFunctionAbstract $f): string
    {
        $params = [];
        foreach ($f->getParameters() as $p) {
            $s = '';
            if ($p->hasType()) {
                $s .= $p->getType() . ' ';
            }
            $s .= ($p->isVariadic() ? '...' : '') . '$' . $p->getName();
            if ($p->isDefaultValueAvailable()) {
                try {
                    $s .= ' = ' . (is_array($p->getDefaultValue()) ? '[]' : var_export($p->getDefaultValue(), true));
                } catch (\Throwable) {
                }
            }
            $params[] = $s;
        }
        $out = '(' . implode(', ', $params) . ')';
        if ($f->hasReturnType()) {
            $out .= ': ' . $f->getReturnType();
        }
        return $out;
    }

    private static function members(string $class, string $prefix, bool $static): array
    {
        $items = [];
        $seen = [];
        $classes = [$class];
        // Facades forward to their root object; models forward to the query builder.
        if ($static && is_subclass_of($class, 'Illuminate\Support\Facades\Facade')) {
            try {
                $root = $class::getFacadeRoot();
                if (is_object($root)) {
                    $classes[] = get_class($root);
                }
            } catch (\Throwable) {
            }
        }
        if ($static && is_subclass_of($class, 'Illuminate\Database\Eloquent\Model')) {
            $classes[] = 'Illuminate\Database\Eloquent\Builder';
            $classes[] = 'Illuminate\Database\Query\Builder';
        }
        foreach ($classes as $ci => $cn) {
            if (!class_exists($cn) && !interface_exists($cn) && !trait_exists($cn)) {
                continue;
            }
            $r = new \ReflectionClass($cn);
            foreach ($r->getMethods(\ReflectionMethod::IS_PUBLIC) as $mth) {
                $n = $mth->getName();
                if (isset($seen['m' . $n]) || str_starts_with($n, '__')) {
                    continue;
                }
                if ($static && $ci === 0 && !$mth->isStatic() && !$r->isInterface() && !is_subclass_of($class, 'Illuminate\Support\Facades\Facade') && !is_subclass_of($class, 'Illuminate\Database\Eloquent\Model')) {
                    continue;
                }
                if ($prefix !== '' && stripos($n, $prefix) !== 0) {
                    continue;
                }
                $seen['m' . $n] = true;
                $sig = self::signature($mth);
                $items[] = ['label' => $n, 'kind' => 'method', 'detail' => $sig . ($ci > 0 ? '  ← ' . $cn : ''), 'insert' => $mth->getNumberOfParameters() === 0 ? $n . '()' : $n . '($1)'];
            }
            foreach ($r->getProperties(\ReflectionProperty::IS_PUBLIC) as $p) {
                if ($static !== $p->isStatic() && !($static === false)) {
                    continue;
                }
                $n = $p->getName();
                if (($prefix !== '' && stripos($n, ltrim($prefix, '$')) !== 0) || isset($seen['p' . $n])) {
                    continue;
                }
                $seen['p' . $n] = true;
                $items[] = ['label' => $static ? '$' . $n : $n, 'kind' => 'property', 'detail' => $p->hasType() ? (string) $p->getType() : '', 'insert' => $static ? '$' . $n : $n];
            }
            if ($static) {
                foreach ($r->getReflectionConstants() as $k) {
                    $n = $k->getName();
                    if (!$k->isPublic() || ($prefix !== '' && stripos($n, $prefix) !== 0) || isset($seen['c' . $n])) {
                        continue;
                    }
                    $seen['c' . $n] = true;
                    $items[] = ['label' => $n, 'kind' => 'const', 'detail' => '', 'insert' => $n];
                }
            }
        }
        usort($items, static fn($a, $b) => strcmp($a['label'], $b['label']));
        return $items;
    }

    private static function classes(string $prefix): array
    {
        $prefix = ltrim($prefix, '\\');
        $names = [];
        $add = static function ($n) use (&$names, $prefix) {
            if ($prefix === '' || stripos($n, $prefix) === 0) {
                $names[$n] = true;
            }
        };
        foreach (array_merge(get_declared_classes(), get_declared_interfaces()) as $n) {
            if (!str_contains($n, '@anonymous')) {
                $add($n);
            }
        }
        $cwd = PaddockTinker::$cwd;
        $cm = $cwd . '/vendor/composer/autoload_classmap.php';
        if (is_file($cm)) {
            try {
                $map = (static function ($f) {
                    return include $f;
                })($cm);
                if (is_array($map)) {
                    foreach (array_keys($map) as $n) {
                        $add($n);
                    }
                }
            } catch (\Throwable) {
            }
        }
        $psr = $cwd . '/vendor/composer/autoload_psr4.php';
        if (is_file($psr) && $prefix !== '') {
            try {
                $map = (static function ($f) {
                    return include $f;
                })($psr);
                $budget = 3000;
                foreach ((array) $map as $ns => $dirs) {
                    if (stripos($prefix, $ns) !== 0 && stripos($ns, $prefix) !== 0) {
                        continue;
                    }
                    foreach ((array) $dirs as $dir) {
                        if (!is_dir($dir)) {
                            continue;
                        }
                        $it = new \RecursiveIteratorIterator(new \RecursiveDirectoryIterator($dir, \FilesystemIterator::SKIP_DOTS));
                        foreach ($it as $file) {
                            if ($budget-- <= 0) {
                                break 3;
                            }
                            if ($file->getExtension() !== 'php') {
                                continue;
                            }
                            $rel = substr($file->getPathname(), strlen(rtrim($dir, '/')) + 1, -4);
                            $add($ns . str_replace('/', '\\', $rel));
                        }
                    }
                }
            } catch (\Throwable) {
            }
        }
        $items = [];
        $keys = array_keys($names);
        sort($keys, SORT_STRING | SORT_FLAG_CASE);
        foreach ($keys as $n) {
            $short = str_contains($prefix, '\\') ? $n : (strrchr('\\' . $n, '\\') ? substr(strrchr('\\' . $n, '\\'), 1) : $n);
            $items[] = ['label' => $n, 'kind' => 'class', 'detail' => $short === $n ? '' : $n, 'insert' => $n];
            if (count($items) >= 300) {
                break;
            }
        }
        return $items;
    }

    private static function functions(string $prefix): array
    {
        $items = [];
        $defined = get_defined_functions();
        foreach (array_merge($defined['user'], $defined['internal']) as $f) {
            if ($prefix !== '' && stripos($f, $prefix) !== 0) {
                continue;
            }
            $detail = '';
            $n = 0;
            try {
                $r = new \ReflectionFunction($f);
                $detail = self::signature($r);
                $n = $r->getNumberOfParameters();
            } catch (\Throwable) {
            }
            $items[] = ['label' => $f, 'kind' => 'function', 'detail' => $detail, 'insert' => $n === 0 ? $f . '()' : $f . '($1)'];
            if (count($items) >= 200) {
                break;
            }
        }
        return $items;
    }
}

// ---------------------------------------------------------------- main (global scope)

PaddockTinker::init();
$__ptk_mode = (string) (PaddockTinker::$req['mode'] ?? 'run');

if ($__ptk_mode === 'detect') {
    PaddockTinker::$booting = false;
    $__ptk_found = null;
    $__ptk_list = [];
    foreach (PaddockTinkerDrivers::table() as $__ptk_d) {
        $__ptk_hit = false;
        try {
            $__ptk_hit = PaddockTinkerDrivers::detects($__ptk_d['id'], PaddockTinker::$cwd);
        } catch (\Throwable) {
        }
        if ($__ptk_hit && $__ptk_found === null) {
            $__ptk_found = $__ptk_d['id'];
        }
        $__ptk_e = ['id' => $__ptk_d['id'], 'label' => $__ptk_d['label'], 'detected' => $__ptk_hit];
        if ($__ptk_d['id'] === 'custom') {
            $__ptk_e['present'] = is_file(PaddockTinker::$cwd . '/paddock-tinker-driver.php');
            $__ptk_e['trusted'] = $__ptk_e['present'] && PaddockTinker::$opts['custom_driver_trusted'];
        }
        $__ptk_list[] = $__ptk_e;
    }
    PaddockTinker::emit(['t' => 'drivers', 'selected' => $__ptk_found ?? 'plain', 'drivers' => $__ptk_list]);
    exit(0);
}

$__ptk_boot = PaddockTinker::boot();
if (PaddockTinker::$driver !== null) {
    try {
        if ($__ptk_boot !== null) {
            require $__ptk_boot;
            if (PaddockTinker::$driver['id'] === 'craft') {
                // bootstrap/console.php returned the application; Craft::$app is set.
            }
        }
    } catch (\Throwable $__ptk_e) {
        PaddockTinker::$booting = false;
        PaddockTinker::start();
        PaddockTinker::emitThrowable($__ptk_e);
        exit(0);
    }
    PaddockTinker::afterBoot();

    if ($__ptk_mode === 'complete') {
        PaddockTinkerComplete::run();
        exit(0);
    }

    try {
        $__ptk_plan = PaddockTinker::plan();
    } catch (\ParseError $__ptk_e) {
        PaddockTinker::emit([
            't' => 'error',
            'class' => 'ParseError',
            'message' => $__ptk_e->getMessage(),
            'file' => 'tinker',
            'line' => max(1, $__ptk_e->getLine()),
            'trace' => [],
        ]);
        PaddockTinker::$ok = false;
        $__ptk_plan = [];
    }
    foreach ($__ptk_plan as $__ptk_c) {
        $__ptk_code = PaddockTinker::before($__ptk_c);
        if ($__ptk_code === null) {
            continue;
        }
        try {
            // By design: this evaluates the user's own snippet, and nothing else.
            $__ptk_val = eval($__ptk_code);
        } catch (\Throwable $__ptk_e) {
            PaddockTinker::fail($__ptk_e);
            break;
        }
        if (!PaddockTinker::after($__ptk_c, $__ptk_val)) {
            break;
        }
    }
}
exit(0);
