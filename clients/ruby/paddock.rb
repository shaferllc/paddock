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
# (4318, errors), PADDOCK_SITE (default: script name).
require "net/http"
require "json"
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

  def post(port, path, body, type, timeout = 1)
    Net::HTTP.start(host, port.to_i, open_timeout: timeout, read_timeout: timeout, write_timeout: timeout) do |h|
      h.post(path, body, "content-type" => type)
    end
  rescue StandardError, Timeout::Error
    nil
  end

  def send_event(payload, timeout = 1)
    payload = { site: site }.merge(payload)
    body = begin
      payload.to_json
    rescue StandardError
      payload.merge(value: payload[:value].inspect).to_json
    end
    post(ENV["DUMPS_PORT"] || 9912, "/", body, "application/json", timeout)
  end

  def dump(value, label: nil, color: nil, pause: false, screen: nil, **extra)
    send_event({ type: "dump", value: value, label: label, color: color, pause: pause, screen: screen }.merge(extra), pause ? 65 : 1)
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
    event = { event_id: id, timestamp: now, platform: "ruby", level: level, server_name: site,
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
