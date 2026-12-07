// Paddock Tinker runtime for C# (compiled next to the user's code).
global using static PaddockRt;

using System.Collections;
using System.Diagnostics;
using System.Reflection;
using System.Text;
using System.Text.Json;

public static class PaddockRt
{
    static readonly Stopwatch Clock = Stopwatch.StartNew();
    static Stream Raw;
    static bool ok = true;

    static void Emit(string t, Dictionary<string, object> f)
    {
        f["t"] = t;
        f["n"] = Environment.GetEnvironmentVariable("PADDOCK_TINKER_NONCE");
        var bytes = Encoding.UTF8.GetBytes(JsonSerializer.Serialize(f, new JsonSerializerOptions { MaxDepth = 256 }) + "\n");
        lock (Clock)
        {
            Raw.Write(bytes);
            Raw.Flush();
        }
    }

    static Dictionary<string, object> Map(params (string, object)[] kv) => kv.ToDictionary(p => p.Item1, p => p.Item2);

    static int Line(StackTrace trace) =>
        trace.GetFrames().FirstOrDefault(f => f.GetFileName()?.EndsWith("tinker") == true)?.GetFileLineNumber() ?? 0;

    static object Here() => Line(new StackTrace(true)) is var l and > 0 ? l : null;

    class Capture : TextWriter
    {
        public override Encoding Encoding => Encoding.UTF8;
        public override void Write(char value) => Write(value.ToString());
        public override void Write(char[] buffer, int index, int count) => Write(new string(buffer, index, count));
        public override void Write(string value)
        {
            if (!string.IsNullOrEmpty(value)) Emit("stdout", Map(("line", Here()), ("text", value)));
        }
        public override void WriteLine(string value) => Write(value + "\n");
    }

    public static void Begin()
    {
        Raw = Console.OpenStandardOutput();
        Console.SetOut(new Capture());
        AppDomain.CurrentDomain.ProcessExit += (_, _) => End();
        AppDomain.CurrentDomain.UnhandledException += (_, e) =>
        {
            Fail((Exception)e.ExceptionObject);
            End();
            Environment.Exit(0);
        };
        Emit("start", Map(("driver", Environment.GetEnvironmentVariable("PADDOCK_TINKER_DRIVER")), ("language", "csharp"),
            ("runtime", ".NET " + Environment.Version), ("cwd", Environment.CurrentDirectory)));
    }

    static bool ended;
    static void End()
    {
        if (ended) return;
        ended = true;
        Emit("end", Map(("ms", Clock.Elapsed.TotalMilliseconds), ("memory_peak", Process.GetCurrentProcess().WorkingSet64), ("queries", 0), ("ok", ok)));
    }

    public static void Fail(Exception e)
    {
        ok = false;
        var line = Line(new StackTrace(e, true));
        Emit("error", Map(("class", e.GetType().FullName), ("message", e.Message), ("file", line > 0 ? "tinker" : ""), ("line", line), ("trace", new object[0])));
    }

    public static void Result(int line, object value) => Emit("result", Map(("line", line), ("value", Node(value, 0, new()))));

    public static T dump<T>(T value)
    {
        Emit("dump", Map(("line", Here()), ("value", Node(value, 0, new()))));
        return value;
    }

    static Dictionary<string, object> Str(string s, string cls = null)
    {
        var n = Map(("k", "string"), ("v", s.Length > 20000 ? s[..20000] : s), ("len", s.Length), ("truncated", s.Length > 20000));
        if (cls != null) n["class"] = cls;
        return n;
    }

    static string Name(Type t) => t.IsGenericType
        ? t.Name.Split('`')[0] + "<" + string.Join(", ", t.GetGenericArguments().Select(Name)) + ">"
        : t.Name;

    static Dictionary<string, object> Node(object v, int depth, HashSet<object> seen)
    {
        switch (v)
        {
            case null: return Map(("k", "null"));
            case bool b: return Map(("k", "bool"), ("v", b));
            case string s: return Str(s);
            case char c: return Str(c.ToString());
            case Enum e: return Map(("k", "enum"), ("class", Name(e.GetType())), ("case", e.ToString()), ("value", e.ToString("D")));
            case sbyte or byte or short or ushort or int or uint or long or ulong:
                var big = decimal.Parse(v.ToString());
                return Math.Abs(big) < 9007199254740992m ? Map(("k", "int"), ("v", v)) : Map(("k", "int"), ("v", 0), ("s", v.ToString()));
            case float or double or decimal:
                var d = Convert.ToDouble(v);
                return double.IsFinite(d) ? Map(("k", "float"), ("v", v)) : Map(("k", "float"), ("v", null), ("repr", d.ToString()));
            case DateTime t: return Map(("k", "datetime"), ("class", "DateTime"), ("iso", t.ToString("o")), ("human", t.ToString()));
            case DateTimeOffset t: return Map(("k", "datetime"), ("class", "DateTimeOffset"), ("iso", t.ToString("o")), ("human", t.ToString()));
            case Delegate f: return Map(("k", "closure"), ("file", f.Method.Name), ("line", 0));
            case Type or MemberInfo or Guid or TimeSpan or Uri or Task: return Str(v.ToString(), Name(v.GetType()));
        }
        var type = v.GetType();
        if (depth >= 6) return Map(("k", "depth"), ("class", Name(type)));
        if (!seen.Add(v) && !type.IsValueType) return Map(("k", "recursion"), ("ref", "#"));
        try
        {
            if (v is IDictionary map)
            {
                var items = new List<object>();
                foreach (DictionaryEntry e in map)
                {
                    if (items.Count == 200) break;
                    items.Add(Map(("key", e.Key.ToString()), ("value", Node(e.Value, depth + 1, seen))));
                }
                return Map(("k", "array"), ("len", map.Count), ("list", false), ("items", items), ("truncated", map.Count > 200));
            }
            if (v is IEnumerable list)
            {
                // At most one past the limit: the sequence may be endless.
                var taken = list.Cast<object>().Take(201).ToList();
                var items = taken.Take(200).Select((x, i) => Map(("key", i), ("value", Node(x, depth + 1, seen)))).ToList();
                var len = v is ICollection c ? c.Count : items.Count;
                return Map(("k", "array"), ("len", len), ("list", true), ("items", items), ("truncated", taken.Count > 200));
            }
            const BindingFlags Public = BindingFlags.Public | BindingFlags.Instance;
            object Read(Func<object> get)
            {
                try { return Node(get(), depth + 1, seen); }
                catch (Exception e) { return Str($"[threw: {(e.InnerException ?? e).Message}]"); }
            }
            var props = type.GetProperties(Public).Where(p => p.CanRead && p.GetIndexParameters().Length == 0)
                .Select(p => Map(("name", p.Name), ("vis", "public"), ("value", Read(() => p.GetValue(v)))))
                .Concat(type.GetFields(Public).Select(f => Map(("name", f.Name), ("vis", "public"), ("value", Read(() => f.GetValue(v))))))
                .Take(200).ToList();
            return props.Count == 0 ? Str(v.ToString(), Name(type)) : Map(("k", "object"), ("class", Name(type)), ("id", ""), ("props", props));
        }
        finally
        {
            seen.Remove(v);
        }
    }
}
