# Paddock Tinker runner for Ruby. Piped on stdin; request in PADDOCK_TINKER_REQ.
# Speaks docs/tinker-protocol.md. Kept compatible with Ruby 2.6.
# The project's gems must be activated before anything loads a default gem
# (json): otherwise Bundler refuses the Gemfile's version.
bundle_error = nil
bundle = ENV.delete("PADDOCK_TINKER_BUNDLE")
if bundle && (bundle != "auto" || File.file?("Gemfile"))
  begin
    require "bundler/setup"
  rescue Exception => e
    bundle_error = e
  end
end
require "json"
require "date"
require "stringio"

module PaddockTinker
  REQ = JSON.parse(ENV.delete("PADDOCK_TINKER_REQ").unpack1("m"))
  OPT = REQ["options"] || {}
  OUT = $stdout.dup
  OUT.sync = true
  START = Time.now
  @queries = 0
  @budget = OPT["max_nodes"] || 20000

  class << self
    attr_reader :queries

    def emit(t, h = {})
      h = { "t" => t }.merge(h)
      h["n"] = REQ["nonce"] if REQ["nonce"]
      OUT.write(JSON.generate(h) + "\n")
    end

    def user_line
      loc = caller_locations.find { |l| l.path == "tinker" }
      loc && loc.lineno
    end

    def utf8(s)
      s = s.to_s.dup.force_encoding("UTF-8")
      s.valid_encoding? ? s : s.scrub("?")
    end

    def str(s, cls = nil)
      max = OPT["max_string"] || 20000
      s = utf8(s)
      n = { "k" => "string", "v" => s[0, max], "len" => s.length, "truncated" => s.length > max }
      n["class"] = cls if cls
      n
    end

    def node(v, d = 0, seen = [])
      @budget -= 1
      max = OPT["max_items"] || 200
      case v
      when nil then return { "k" => "null" }
      when true, false then return { "k" => "bool", "v" => v }
      when Integer then return v.abs < 2**53 ? { "k" => "int", "v" => v } : { "k" => "int", "v" => 0, "s" => v.to_s }
      when Float then return v.finite? ? { "k" => "float", "v" => v } : { "k" => "float", "v" => nil, "repr" => v.to_s }
      when String then return str(v)
      when Symbol then return str(v.inspect, "Symbol")
      when Time, Date then return { "k" => "datetime", "class" => v.class.name, "iso" => v.respond_to?(:iso8601) ? v.iso8601 : v.to_s, "human" => v.to_s }
      when Proc then return { "k" => "closure", "file" => v.source_location.to_a[0].to_s, "line" => v.source_location.to_a[1].to_i }
      when Module then return str(v.name || v.inspect, v.class.name)
      end
      cls = v.class.name.to_s
      return { "k" => "datetime", "class" => cls, "iso" => v.iso8601, "human" => v.to_s } if cls == "ActiveSupport::TimeWithZone"
      ref = "##{v.object_id}"
      return { "k" => "recursion", "ref" => ref } if seen.include?(v.object_id)
      return { "k" => "depth", "class" => cls } if d >= (OPT["max_depth"] || 6) || @budget <= 0
      seen += [v.object_id]
      kid = ->(x) { node(x, d + 1, seen) }
      if defined?(ActiveRecord::Base) && v.is_a?(ActiveRecord::Base)
        attrs = v.attributes.map { |k, x| [k, kid.(x)] }.to_h
        rels = v.class.reflect_on_all_associations.select { |a| v.association(a.name).loaded? }
                .map { |a| [a.name.to_s, kid.(v.association(a.name).target)] }.to_h
        return { "k" => "model", "class" => cls, "table" => v.class.table_name, "attributes" => attrs, "relations" => rels,
                 "dirty" => v.changed, "exists" => v.persisted?, "id" => ref, "key" => v.id.to_s }
      end
      if defined?(ActiveRecord::Relation) && v.is_a?(ActiveRecord::Relation)
        rows = v.limit_value ? v.to_a : v.limit(max + 1).to_a
        return { "k" => "collection", "class" => cls, "len" => [rows.size, max].min, "items" => rows.first(max).map(&kid), "truncated" => rows.size > max }
      end
      case v
      when Hash
        items = v.first(max).map { |k, x| { "key" => k.is_a?(Integer) ? k : utf8(k), "value" => kid.(x) } }
        return { "k" => "array", "len" => v.size, "list" => false, "items" => items, "truncated" => v.size > max }
      when Array, Range
        xs = v.is_a?(Range) ? v.first(max + 1) : v
        items = xs.first(max).each_with_index.map { |x, i| { "key" => i, "value" => kid.(x) } }
        return { "k" => "array", "len" => xs.size, "list" => true, "items" => items, "truncated" => xs.size > max }
      end
      props = if v.is_a?(Struct)
                v.to_h.map { |k, x| [k.to_s, x] }
              else
                v.instance_variables.map { |i| [i.to_s.sub("@", ""), v.instance_variable_get(i)] }
              end
      return str(v.inspect, cls) if props.empty?
      { "k" => "object", "class" => cls, "id" => ref, "truncated" => props.size > max,
        "props" => props.first(max).map { |k, x| { "name" => k, "vis" => v.is_a?(Struct) ? "public" : "private", "value" => kid.(x) } } }
    end

    def fail_with(e)
      frames = (e.backtrace_locations || []).first(30).map { |l| { "file" => l.path, "line" => l.lineno, "call" => l.label.to_s } }
      f = frames.find { |x| x["file"] == "tinker" }
      line = f ? f["line"] : 0
      line = e.message[/tinker:(\d+)/, 1].to_i if e.is_a?(SyntaxError)
      emit("error", "class" => e.class.name, "message" => utf8(e.message), "file" => line > 0 ? "tinker" : "", "line" => line, "trace" => frames)
    end

    def watch_sql
      return unless defined?(ActiveSupport::Notifications) && OPT.fetch("trace_queries", true)
      ActiveSupport::Notifications.subscribe("sql.active_record") do |_n, from, to, _id, p|
        next if %w[SCHEMA TRANSACTION].include?(p[:name])
        @queries += 1
        binds = p[:type_casted_binds]
        binds = binds.call if binds.respond_to?(:call)
        emit("query", "sql" => p[:sql], "bindings" => Array(binds).map { |b| b.is_a?(Numeric) || b.nil? ? b : utf8(b) },
                      "ms" => ((to - from) * 1000).round(2), "connection" => "activerecord", "line" => user_line)
      end
    end
  end

  # Rails.logger and every stdlib Logger go through `add`. ActiveRecord's own
  # SQL debug lines are dropped: they are already `query` events.
  module LogTap
    def add(severity, message = nil, progname = nil)
      severity ||= ::Logger::UNKNOWN
      return super(severity, message, progname) if severity < level
      if message.nil?
        if block_given?
          message = yield
        else
          message, progname = progname, nil
        end
      end
      text = message.is_a?(Exception) ? "#{message.message} (#{message.class})" : message.is_a?(String) ? message : message.inspect
      plain = PaddockTinker.utf8(text).gsub(/\e\[[\d;]*m/, "")
      unless plain =~ /\A\s*(↳|(CACHE )?([\w:]+ )*\(\d+\.\d+ms\))/
        PaddockTinker.emit("log", "level" => %w[debug info warn error fatal unknown][severity] || "unknown", "message" => plain)
      end
      # A logger pointed at the captured stdout would show the line twice.
      dev = @logdev.respond_to?(:dev) && @logdev.dev
      return true if dev.is_a?(Capture)
      super(severity, message, progname)
    end
  end

  class Capture < StringIO
    def write(*a)
      s = a.join
      PaddockTinker.emit("stdout", "line" => PaddockTinker.user_line, "text" => PaddockTinker.utf8(s)) unless s.empty?
      s.bytesize
    end
  end
end

module Kernel
  private

  def dump(*args)
    args.each { |a| PaddockTinker.emit("dump", "line" => PaddockTinker.user_line, "value" => PaddockTinker.node(a)) }
    args.size > 1 ? args : args.first
  end
end

req = PaddockTinker::REQ
opt = PaddockTinker::OPT
$stdout = $stderr = PaddockTinker::Capture.new
Dir.chdir(req["cwd"])
$LOAD_PATH.unshift(req["cwd"], File.join(req["cwd"], "lib"))
driver = "plain"
version = nil
boot_error = bundle_error
if req["project"] && !boot_error
  begin
    if File.file?("config/environment.rb") && File.file?("config/application.rb")
      driver = "rails"
      require File.expand_path("config/environment")
      version = Rails.version
    else
      app = %w[app.rb main.rb].find { |f| File.file?(f) && File.read(f).include?("sinatra") }
      if app
        driver = "sinatra"
        require File.expand_path(app)
      end
    end
  rescue Exception => e
    boot_error = e
  end
end
start = { "driver" => driver, "language" => "ruby", "runtime" => "Ruby #{RUBY_VERSION}", "cwd" => req["cwd"] }
start["framework_version"] = version if version
PaddockTinker.emit("start", start)
ok = true
if boot_error
  PaddockTinker.fail_with(boot_error)
  ok = false
else
  PaddockTinker.watch_sql
  require "logger"
  Logger.prepend(PaddockTinker::LogTap)
  run = lambda do
    value = eval(req["code"], TOPLEVEL_BINDING, "tinker", 1)
    last = req["code"].lines.map(&:strip).reject { |l| l.empty? || l.start_with?("#") }.last.to_s
    unless value.nil? && last =~ /\A(puts|print|p|pp|dump)\b/
      PaddockTinker.emit("result", "line" => req["code"].rstrip.lines.size, "value" => PaddockTinker.node(value))
    end
  end
  begin
    if opt["read_only"]
      raise "Read-only runs are only supported for ActiveRecord projects in Ruby." unless defined?(ActiveRecord::Base)
      ActiveRecord::Base.transaction do
        run.call
        raise ActiveRecord::Rollback
      end
    else
      run.call
    end
  rescue SystemExit
    # `exit` in a scratchpad is not an error
  rescue Exception => e
    PaddockTinker.fail_with(e)
    ok = false
  end
end
PaddockTinker.emit("end", "ms" => ((Time.now - PaddockTinker::START) * 1000).round(2), "memory_peak" => 0, "queries" => PaddockTinker.queries, "ok" => ok)
exit!(0)
