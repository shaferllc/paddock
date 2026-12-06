# Paddock debug tools for Rails 7+: copy this to config/initializers/paddock.rb
# and clients/ruby/paddock.rb to lib/paddock.rb. Development only.
#
# Paddock runs the app with DUMPS_PORT / PADDOCK_TRACES_PORT / PADDOCK_SITE
# already set, so nothing here needs configuring.
if Rails.env.development?
  require Rails.root.join("lib/paddock")

  # Every request -> Requests / Performance.
  Rails.application.config.middleware.insert(0, Paddock::Middleware)

  # Every ActiveRecord query -> Queries (N+1 and slow-query detection).
  ActiveSupport::Notifications.subscribe("sql.active_record") do |_name, start, finish, _id, payload|
    next if %w[SCHEMA TRANSACTION].include?(payload[:name]) || payload[:cached]

    binds = (payload[:type_casted_binds].respond_to?(:call) ? payload[:type_casted_binds].call : payload[:type_casted_binds]) || []
    Paddock.query(payload[:sql], binds.map(&:to_s), (finish - start) * 1000)
  end

  # Every error Rails reports, handled or not -> Exceptions. (The Rack
  # middleware cannot see them: DebugExceptions renders the error page first.)
  Rails.error.subscribe(Class.new do
    def report(error, handled:, severity:, context:, source: nil)
      Paddock.capture_exception(error, handled ? "warning" : "error")
    end
  end.new)
end
