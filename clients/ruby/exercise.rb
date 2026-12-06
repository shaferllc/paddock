require_relative "paddock"

if ENV["PADDOCK_EXERCISE"] == "log"
  Paddock::Logger.new.add(::Logger::WARN, "remote slow 12 password=hunter2", "t")
  exit 0
end

Paddock.dump({ a: 1 }, label: "lbl", color: "green", request: "/x")
Paddock.dump(Object.new, label: "odd")
Paddock.measure("work") {}
Paddock.query("select * from users where id = ?", [1], 12)
app = ->(_env) { [201, {}, []] }
Paddock::Middleware.new(app).call("REQUEST_METHOD" => "GET", "PATH_INFO" => "/hello", "QUERY_STRING" => "x=1")
Paddock.install_exception_hook
raise "boom"
