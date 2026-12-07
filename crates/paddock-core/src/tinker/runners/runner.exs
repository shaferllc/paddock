# Paddock Tinker runner for Elixir (run with `elixir` or `mix run`).
defmodule PaddockTinker do
  def q(s) do
    s = if String.valid?(s), do: s, else: inspect(s)

    "\"" <>
      Regex.replace(~r/[\x00-\x1f"\\]/, s, fn <<c>> ->
        "\\u" <> (c |> Integer.to_string(16) |> String.pad_leading(4, "0"))
      end) <> "\""
  end

  def emit(t, body) do
    nonce = System.get_env("PADDOCK_TINKER_NONCE") || ""
    IO.write(:stdio, "{\"t\":\"#{t}\"," <> body <> ",\"n\":" <> q(nonce) <> "}\n")
  end

  def node(nil, _), do: ~s({"k":"null"})
  def node(v, _) when is_boolean(v), do: ~s({"k":"bool","v":#{v}})
  def node(v, _) when is_integer(v) and abs(v) < 9_007_199_254_740_992, do: ~s({"k":"int","v":#{v}})
  def node(v, _) when is_float(v), do: ~s({"k":"float","v":#{v}})

  def node(v, _) when is_binary(v) do
    if String.valid?(v),
      do: ~s({"k":"string","v":#{q(String.slice(v, 0, 20000))},"len":#{String.length(v)}}),
      else: other(v)
  end

  def node(v, d) when d >= 6, do: other(v)

  def node(v, d) when is_list(v) do
    if List.improper?(v) do
      other(v)
    else
      items =
        v
        |> Enum.take(200)
        |> Enum.with_index()
        |> Enum.map(fn {x, i} -> ~s({"key":#{i},"value":#{node(x, d + 1)}}) end)

      ~s({"k":"array","len":#{length(v)},"list":true,"items":[#{Enum.join(items, ",")}]})
    end
  end

  def node(v, d) when is_tuple(v), do: node(Tuple.to_list(v), d)

  def node(%mod{} = v, d) do
    props =
      v
      |> Map.from_struct()
      |> Enum.reject(fn {k, _} -> k == :__meta__ end)
      |> Enum.map(fn {k, x} -> ~s({"name":#{q(to_string(k))},"vis":"public","value":#{node(x, d + 1)}}) end)

    ~s({"k":"object","class":#{q(inspect(mod))},"id":"","props":[#{Enum.join(props, ",")}]})
  end

  def node(v, d) when is_map(v) do
    items =
      v
      |> Enum.take(200)
      |> Enum.map(fn {k, x} ->
        key = if is_binary(k), do: k, else: inspect(k)
        ~s({"key":#{q(key)},"value":#{node(x, d + 1)}})
      end)

    ~s({"k":"array","len":#{map_size(v)},"list":false,"items":[#{Enum.join(items, ",")}]})
  end

  def node(v, _), do: other(v)
  defp other(v), do: ~s({"k":"string","v":#{q(inspect(v))},"len":0})

  # Ecto announces every query through telemetry, in the process that ran it.
  def watch_ecto(counter) do
    :erlang.system_flag(:backtrace_depth, 30)

    if Code.ensure_loaded?(:telemetry) do
      for {app, _, _} <- Application.loaded_applications(),
          repo <- Application.get_env(app, :ecto_repos, []),
          Code.ensure_loaded?(repo) and function_exported?(repo, :config, 0),
          prefix = repo.config()[:telemetry_prefix],
          is_list(prefix) do
        apply(:telemetry, :attach, [{__MODULE__, repo}, prefix ++ [:query], &__MODULE__.on_query/4, {repo, counter}])
      end
    end
  end

  def on_query(_event, measurements, meta, {repo, counter}) do
    :counters.add(counter, 1, 1)
    us = System.convert_time_unit(measurements[:total_time] || 0, :native, :microsecond)
    {:current_stacktrace, stack} = Process.info(self(), :current_stacktrace)

    line =
      Enum.find_value(stack, "null", fn {_, _, _, info} ->
        if to_string(info[:file]) == "tinker", do: info[:line]
      end)

    binds =
      Enum.map_join(meta[:params] || [], ",", fn
        nil -> "null"
        b when is_number(b) or is_boolean(b) -> to_string(b)
        b when is_binary(b) -> q(b)
        b -> q(inspect(b))
      end)

    emit("query", ~s("sql":#{q(meta[:query] || "")},"bindings":[#{binds}],"ms":#{us / 1000},"connection":#{q(inspect(repo))},"line":#{line}))
  end

  def run do
    emit("start", ~s("driver":"plain","language":"elixir","runtime":#{q("Elixir " <> System.version())}))
    code = System.get_env("PADDOCK_TINKER_CODE") || ""

    counter = :counters.new(1, [])

    ok =
      try do
        # A repo whose config raises costs its query events, not the run.
        try do
          watch_ecto(counter)
        catch
          kind, reason ->
            emit("warning", ~s("severity":"Paddock","message":#{q("query capture unavailable: " <> inspect({kind, reason}))},"file":"","line":0))
        end

        {value, _} = Code.eval_string(code, [], file: "tinker")
        emit("result", ~s("line":null,"value":#{node(value, 0)}))
        true
      rescue
        e ->
          line =
            Map.get(e, :line) ||
              Enum.find_value(__STACKTRACE__, 0, fn {_, _, _, info} ->
                if to_string(info[:file]) == "tinker", do: info[:line]
              end)

          emit("error", ~s("class":#{q(inspect(e.__struct__))},"message":#{q(Exception.message(e))},"file":"tinker","line":#{line},"trace":[]))
          false
      catch
        kind, reason ->
          emit("error", ~s("class":#{q(to_string(kind))},"message":#{q(inspect(reason))},"file":"tinker","line":0,"trace":[]))
          false
      end

    emit("end", ~s("ms":0,"memory_peak":#{:erlang.memory(:total)},"queries":#{:counters.get(counter, 1)},"ok":#{ok}))
  end
end

PaddockTinker.run()
