# Tinker completion for Ruby. REQ["code"] is the text before the cursor. It is
# scanned, never evaluated: receivers come from literals, constants and `.new`,
# so no user expression runs. Kept compatible with Ruby 2.6.
if ENV.delete("PADDOCK_TINKER_BUNDLE")
  begin
    require "bundler/setup"
  rescue Exception
  end
end
require "json"
require "stringio"

module PaddockComplete
  REQ = JSON.parse(ENV.delete("PADDOCK_TINKER_REQ").unpack1("m"))
  GUARD = ENV.delete("PADDOCK_TINKER_GUARD").to_s # set while untrusted
  KEYWORDS = %w[alias and begin break case class def defined? do else elsif end ensure false for if in module next nil not or redo rescue retry return self super then true undef unless until when while yield].freeze
  PATH = '(?:"[^"]*"|\'[^\']*\'|\[[^\[\]]*\]|\{[^{}]*\}|:\w+|\d+(?:\.\d+)?|[a-zA-Z_]\w*)(?:::[A-Z]\w*|\.new(?:\([^()]*\))?)*'

  class << self
    def emit(out, t, h)
      h = { "t" => t }.merge(h)
      h["n"] = REQ["nonce"] if REQ["nonce"]
      out.write(JSON.generate(h) + "\n")
    end

    def require_named(head)
      head.scan(/^\s*require(_relative)?[ (]\s*["']([\w\/.\-]+)["']/) do |relative, name|
        next if !REQ["project"] && (relative || name.include?(".."))
        next if name.start_with?("/")
        begin
          if relative
            require File.expand_path(name, REQ["cwd"])
          else
            found = $LOAD_PATH.respond_to?(:resolve_feature_path) && !GUARD.empty? && $LOAD_PATH.resolve_feature_path(name)
            require name unless found && File.realpath(found[1]).start_with?(GUARD + "/")
          end
        rescue Exception
        end
      end
    end

    def constant(path)
      path.split("::").reject(&:empty?).reduce(Object) do |scope, name|
        return nil unless scope.is_a?(Module) && scope.const_defined?(name)
        scope.const_get(name)
      end
    rescue Exception
      nil
    end

    # [:instance, Class] or [:module, Module], else nil.
    def infer(expr, head, depth = 0)
      expr = expr.strip.chomp(";")
      return nil if depth > 8
      literal = { /\A["']/ => String, /\A\[/ => Array, /\A\{/ => Hash, /\A:/ => Symbol, /\A\d+\.\d/ => Float, /\A\d/ => Integer }
      literal.each { |re, cls| return [:instance, cls] if expr =~ re }
      if (m = expr.match(/\A([A-Z]\w*(?:::[A-Z]\w*)*)((?:\.new(?:\([^()]*\))?)?)\z/))
        c = constant(m[1])
        return nil if c.nil?
        return c.is_a?(Class) ? [:instance, c] : nil unless m[2].empty?
        return c.is_a?(Module) ? [:module, c] : [:instance, c.class]
      end
      return nil unless expr =~ /\A[a-z_]\w*\z/
      rhs = head.scan(/(?:^|;)\s*#{expr}\s*=(?![=~>])\s*([^\n;]+)/).last
      rhs && infer(rhs[0], head, depth + 1)
    end

    def items(names, kind, into)
      names.each { |n| into[n.to_s] ||= kind }
    end

    def collect(head, last)
      found = {}
      if (m = last.match(/(#{PATH})(::|&\.|\.)(\w*[?!]?)\z/o))
        kind, c = infer(m[1], head)
        prefix = m[3]
        if kind == :instance
          items(c.public_instance_methods, "method", found)
          if defined?(ActiveRecord::Base) && c < ActiveRecord::Base
            begin
              c.attribute_names.each { |n| found[n] = "property" }
            rescue Exception
            end
          end
        elsif kind == :module
          if m[2] == "::"
            c.constants.each { |n| found[n.to_s] = "const" }
            items(c.singleton_methods, "method", found)
          else
            items(c.public_methods, "method", found)
          end
        end
      else
        prefix = last[/\w*[?!]?\z/].to_s
        items(head.scan(/(?:^|;)\s*([a-z_]\w*)\s*=(?![=~>])/).flatten, "property", found)
        items(head.scan(/^\s*def\s+([a-z_]\w*[?!]?)/).flatten, "method", found)
        items(Object.constants, "class", found)
        items(Kernel.private_instance_methods(false), "function", found)
        items(KEYWORDS, "keyword", found)
      end
      low = prefix.downcase
      list = found.select { |n, _| n =~ /\A\w+[?!=]?\z/ && !n.end_with?("=") && n.downcase.start_with?(low) && (prefix.start_with?("_") || !n.start_with?("_")) }
      list = list.sort_by { |n, _| [n.start_with?(prefix) ? 0 : 1, n.downcase] }.first(200)
      [list.map { |n, k| { "label" => n, "kind" => k } }, prefix]
    end
  end
end

out = $stdout.dup
out.sync = true
$stdout = $stderr = StringIO.new # requires may print
items = []
prefix = ""
begin
  req = PaddockComplete::REQ
  Dir.chdir(req["cwd"])
  if req["project"]
    $LOAD_PATH.unshift(req["cwd"], File.join(req["cwd"], "lib"))
    begin
      require File.expand_path("config/environment") if File.file?("config/environment.rb") && File.file?("config/application.rb")
    rescue Exception
    end
  end
  head, _, last = req["code"].rpartition("\n")
  PaddockComplete.require_named(head)
  items, prefix = PaddockComplete.collect(head, last)
rescue Exception
end
PaddockComplete.emit(out, "completions", "items" => items, "prefix" => prefix)
PaddockComplete.emit(out, "end", "ms" => 0, "memory_peak" => 0, "queries" => 0, "ok" => true)
exit!(0)
