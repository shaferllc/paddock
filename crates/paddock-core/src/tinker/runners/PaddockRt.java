// Paddock Tinker runtime for Java (compiled next to the user's code).
import java.lang.reflect.*;
import java.util.*;

public class PaddockRt {
    static final long START = System.nanoTime();

    static String q(String s) {
        StringBuilder o = new StringBuilder("\"");
        for (char c : s.toCharArray()) {
            if (c == '"' || c == '\\') o.append('\\').append(c);
            else if (c < 32 || Character.isSurrogate(c)) o.append(String.format("\\u%04x", (int) c));
            else o.append(c);
        }
        return o.append('"').toString();
    }

    public static void emit(String t, String body) {
        System.out.println("{\"t\":\"" + t + "\"," + body + ",\"n\":" + q(String.valueOf(System.getenv("PADDOCK_TINKER_NONCE"))) + "}");
        System.out.flush();
    }

    static String str(String s, String cls) {
        String cut = s.length() > 20000 ? s.substring(0, 20000) : s;
        return "{\"k\":\"string\",\"v\":" + q(cut) + ",\"len\":" + s.length() + ",\"truncated\":" + (s.length() > 20000)
            + (cls == null ? "" : ",\"class\":" + q(cls)) + "}";
    }

    static String node(Object v, int d, Set<Object> seen) {
        if (v == null) return "{\"k\":\"null\"}";
        if (v instanceof Boolean) return "{\"k\":\"bool\",\"v\":" + v + "}";
        if (v instanceof Integer || v instanceof Short || v instanceof Byte) return "{\"k\":\"int\",\"v\":" + v + "}";
        if (v instanceof Long l) return Math.abs(l) < (1L << 53) ? "{\"k\":\"int\",\"v\":" + l + "}" : "{\"k\":\"int\",\"v\":0,\"s\":" + q(v.toString()) + "}";
        if (v instanceof Float || v instanceof Double) {
            double x = ((Number) v).doubleValue();
            return Double.isFinite(x) ? "{\"k\":\"float\",\"v\":" + x + "}" : "{\"k\":\"float\",\"v\":null,\"repr\":" + q(v.toString()) + "}";
        }
        if (v instanceof CharSequence || v instanceof Character) return str(v.toString(), null);
        String cls = v.getClass().getSimpleName().isEmpty() ? v.getClass().getName() : v.getClass().getSimpleName();
        if (v instanceof Enum<?> e) return "{\"k\":\"enum\",\"class\":" + q(cls) + ",\"case\":" + q(e.name()) + ",\"value\":" + e.ordinal() + "}";
        if (v instanceof java.time.temporal.Temporal) return "{\"k\":\"datetime\",\"class\":" + q(cls) + ",\"iso\":" + q(v.toString()) + ",\"human\":" + q(v.toString()) + "}";
        if (seen.contains(v)) return "{\"k\":\"recursion\",\"ref\":\"#0\"}";
        if (d >= 6) return "{\"k\":\"depth\",\"class\":" + q(cls) + "}";
        seen.add(v);
        try {
            if (v instanceof Map<?, ?> m) {
                List<String> items = new ArrayList<>();
                for (Map.Entry<?, ?> e : m.entrySet()) {
                    if (items.size() >= 200) break;
                    items.add("{\"key\":" + q(String.valueOf(e.getKey())) + ",\"value\":" + node(e.getValue(), d + 1, seen) + "}");
                }
                return "{\"k\":\"array\",\"len\":" + m.size() + ",\"list\":false,\"items\":[" + String.join(",", items) + "]}";
            }
            if (v instanceof Collection<?> || v.getClass().isArray()) {
                List<Object> xs = new ArrayList<>();
                if (v instanceof Collection<?> c) xs.addAll(c);
                else for (int i = 0; i < Array.getLength(v); i++) xs.add(Array.get(v, i));
                List<String> items = new ArrayList<>();
                for (int i = 0; i < xs.size() && i < 200; i++) items.add("{\"key\":" + i + ",\"value\":" + node(xs.get(i), d + 1, seen) + "}");
                return "{\"k\":\"array\",\"len\":" + xs.size() + ",\"list\":true,\"items\":[" + String.join(",", items) + "]}";
            }
            List<String> props = new ArrayList<>();
            for (Field f : v.getClass().getDeclaredFields()) {
                if (Modifier.isStatic(f.getModifiers()) || !f.trySetAccessible()) continue;
                try {
                    props.add("{\"name\":" + q(f.getName()) + ",\"vis\":\"" + (Modifier.isPublic(f.getModifiers()) ? "public" : "private") + "\",\"value\":" + node(f.get(v), d + 1, seen) + "}");
                } catch (IllegalAccessException ignored) {
                }
            }
            if (props.isEmpty()) return str(String.valueOf(v), v.getClass().getName());
            return "{\"k\":\"object\",\"class\":" + q(cls) + ",\"id\":\"\",\"props\":[" + String.join(",", props) + "]}";
        } finally {
            seen.remove(v);
        }
    }

    static String json(Object v) {
        return node(v, 0, Collections.newSetFromMap(new IdentityHashMap<>()));
    }

    public static void result(int line, Object v) {
        emit("result", "\"line\":" + line + ",\"value\":" + json(v));
    }

    public static void dump(Object v) {
        emit("dump", "\"line\":null,\"value\":" + json(v));
    }

    public static void begin() {
        emit("start", "\"driver\":" + q(System.getenv("PADDOCK_TINKER_DRIVER")) + ",\"language\":\"java\",\"runtime\":" + q("Java " + System.getProperty("java.version")));
    }

    public static void fail(Throwable e) {
        int line = 0;
        int offset = Integer.parseInt(System.getenv("PADDOCK_TINKER_OFFSET"));
        for (StackTraceElement f : e.getStackTrace()) {
            if ("Main.java".equals(f.getFileName())) {
                line = f.getLineNumber() - offset;
                break;
            }
        }
        emit("error", "\"class\":" + q(e.getClass().getName()) + ",\"message\":" + q(String.valueOf(e.getMessage())) + ",\"file\":\"tinker\",\"line\":" + line + ",\"trace\":[]");
    }

    public static void end(boolean ok) {
        Runtime r = Runtime.getRuntime();
        emit("end", "\"ms\":" + (System.nanoTime() - START) / 1_000_000 + ",\"memory_peak\":" + (r.totalMemory() - r.freeMemory()) + ",\"queries\":0,\"ok\":" + ok);
        System.exit(0);
    }
}
