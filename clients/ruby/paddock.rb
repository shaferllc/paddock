# Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).
#
# Paddock client for Ruby 2.6+ (stdlib only). Never raises, never waits more than 1s.
#
#   require_relative "paddock"
#   Paddock.dump({ a: 1 }, label: "state", color: "blue")
#   Paddock.measure("checkout") { ... }
#   use Paddock::Middleware                 # Rack / Rails / Sinatra
#   Paddock.install_exception_hook          # at_exit: report the exception that killed the process
#
# Env: DUMPS_HOST / DUMPS_PORT (default 127.0.0.1:9912), PADDOCK_TRACES_PORT
# (4318, errors), PADDOCK_SITE (default: script name), PADDOCK_ENV / APP_ENV
# (environment tag), PADDOCK_RELEASE, PADDOCK_INGEST_URL + PADDOCK_INGEST_TOKEN (remote).
require "net/http"
require "json"
require "logger"
require "securerandom"
require "time"

module Paddock
  module_function

  def host
    ENV["DUMPS_HOST"] || "127.0.0.1"
  end

  def site
    ENV["PADDOCK_SITE"] || File.basename($PROGRAM_NAME)
  end

  def environment
    e = (ENV["PADDOCK_ENV"] || ENV["APP_ENV"] || ENV["RAILS_ENV"] || ENV["RACK_ENV"]).to_s.strip.downcase
    e = { "prod" => "production", "stage" => "staging", "dev" => "local", "development" => "local", "testing" => "local" }.fetch(e, e)
    e.match?(/\A[a-z0-9._-]{1,32}\z/) ? e : "local"
  end

  # Remote ingest (PADDOCK_INGEST_URL + PADDOCK_INGEST_TOKEN): a URI, else nil.
  def remote
    u = ENV["PADDOCK_INGEST_URL"]
    u && ENV["PADDOCK_INGEST_TOKEN"] ? URI(u.chomp("/")) : nil
  end

  def post(port, path, body, type, timeout = 1)
    hdr = { "content-type" => type, "x-paddock-env" => environment }
    if (r = remote)
      hdr["authorization"] = "Bearer #{ENV['PADDOCK_INGEST_TOKEN']}"
      opts = { open_timeout: timeout, read_timeout: timeout, write_timeout: timeout, use_ssl: r.scheme == "https" }
      return Net::HTTP.start(r.host, r.port, **opts) { |h| h.post(r.path + path, body, hdr) }
    end
    Net::HTTP.start(host, port.to_i, open_timeout: timeout, read_timeout: timeout, write_timeout: timeout) do |h|
      h.post(path, body, hdr)
    end
  rescue StandardError, Timeout::Error
    nil
  end

  def send_event(payload, timeout = 1)
    payload = { site: site, environment: environment }.merge(payload)
    payload[:release] ||= ENV["PADDOCK_RELEASE"] if ENV["PADDOCK_RELEASE"]
    body = begin
      payload.to_json
    rescue StandardError
      payload.merge(value: payload[:value].inspect).to_json
    end
    post(ENV["DUMPS_PORT"] || 9912, remote ? "/dumps" : "/", body, "application/json", timeout)
  end

  def dump(value, label: nil, color: nil, pause: false, screen: nil, **extra)
    send_event({ type: "dump", value: value, label: label, color: color, pause: pause, screen: screen }.merge(extra), pause ? 65 : 1)
  end

  # Remote: POST one line to <ingest>/logs (the daemon redacts secrets). Local: a dump labelled `log:LEVEL`.
  def log(level, message, logger = nil)
    level = level.to_s.downcase
    message = message.to_s
    unless remote
      color = %w[error critical fatal].include?(level) ? "red" : level.start_with?("warn") ? "orange" : "gray"
      return dump({ message: message, logger: logger }, label: "log:#{level.upcase}", color: color)
    end
    body = { level: level, message: message[0, 4000], logger: logger, site: site, environment: environment, time: (Time.now.to_f * 1000).to_i }
    body[:release] = ENV["PADDOCK_RELEASE"] if ENV["PADDOCK_RELEASE"]
    post(nil, "/logs", body.to_json, "application/json")
  rescue StandardError
    nil
  end

  # `Logger.new(Paddock::LogDevice.new)`. Gets formatted lines, so the level is read back
  # from the default format ("W, [time #pid]  WARN -- prog: msg"); anything else is info.
  class LogDevice
    def write(msg)
      m = /\A[A-Z], \[[^\]]*\]\s+(DEBUG|INFO|WARN|ERROR|FATAL|ANY) -- (.*?): (.*)\z/m.match(msg.to_s)
      return Paddock.log("info", msg.to_s.chomp) unless m

      Paddock.log({ "FATAL" => "critical", "ANY" => "info" }.fetch(m[1], m[1]), m[3].chomp, m[2].empty? ? nil : m[2])
    end

    def close; end
  end

  # `Paddock::Logger.new` (or `config.logger = Paddock::Logger.new`): a ::Logger that keeps the real severity.
  class Logger < ::Logger
    LEVELS = %w[debug info warning error critical info].freeze

    def initialize(*)
      super(Paddock::LogDevice.new)
    end

    def add(severity, message = nil, progname = nil)
      severity ||= ::Logger::UNKNOWN
      return true if severity < level

      if message.nil?
        message = block_given? ? yield : progname
        progname = @progname
      end
      Paddock.log(LEVELS[severity] || "info", message.is_a?(String) ? message : message.inspect, progname&.to_s)
      true
    end
  end

  # With a block, times it. Without, starts a timer and returns a lambda that stops it.
  def measure(name)
    t = ->(a) { send_event(type: "measure", name: name, action: a, time_ms: Time.now.to_f * 1000) }
    t.call("start")
    return -> { t.call("stop") } unless block_given?

    begin
      yield
    ensure
      t.call("stop")
    end
  end

  def query(sql, bindings = [], time_ms = 0, **extra)
    send_event({ type: "query", sql: sql, bindings: bindings, time_ms: time_ms }.merge(extra))
  end

  def request(method, url, status, time_ms)
    send_event(type: "request", method: method, url: url, status: status, time_ms: time_ms, request: url)
  end

  # Rack middleware: posts a `request` event per call, reports exceptions, re-raises.
  class Middleware
    def initialize(app)
      @app = app
    end

    def call(env)
      t = Process.clock_gettime(Process::CLOCK_MONOTONIC)
      status = 500
      begin
        res = @app.call(env)
        status = res[0]
        res
      rescue Exception => e # rubocop:disable Lint/RescueException
        Paddock.capture_exception(e)
        raise
      ensure
        qs = env["QUERY_STRING"].to_s
        url = env["PATH_INFO"].to_s + (qs.empty? ? "" : "?#{qs}")
        Paddock.request(env["REQUEST_METHOD"], url, status, (Process.clock_gettime(Process::CLOCK_MONOTONIC) - t) * 1000)
      end
    end
  end

  def capture_exception(e, level = "error")
    frames = (e.backtrace || []).map do |l|
      m = /\A(.*?):(\d+)(?::in [`'](.*)')?\z/.match(l)
      m && { filename: m[1], lineno: m[2].to_i, function: m[3], in_app: !m[1].include?("/gems/") && !m[1].include?("/rubies/") }
    end.compact.reverse # oldest first
    id = SecureRandom.hex(16)
    now = Time.now.utc.iso8601(3)
    event = { event_id: id, timestamp: now, platform: "ruby", level: level, environment: environment, release: ENV["PADDOCK_RELEASE"], server_name: site,
              exception: { values: [{ type: e.class.name, value: e.message, stacktrace: { frames: frames } }] } }
    # The DSN key is how Paddock files the error under this site.
    body = "#{{ event_id: id, sent_at: now, dsn: "http://#{site}@#{host}/1" }.to_json}\n{\"type\":\"event\"}\n#{event.to_json}\n"
    post(ENV["PADDOCK_TRACES_PORT"] || 4318, "/api/1/envelope/", body, "application/x-sentry-envelope")
  rescue StandardError
    nil
  end

  def install_exception_hook
    at_exit { capture_exception($!, "fatal") if $! && !$!.is_a?(SystemExit) }
  end
end
