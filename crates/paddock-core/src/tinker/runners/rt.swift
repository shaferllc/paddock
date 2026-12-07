// Paddock Tinker runtime for Swift (compiled with the user's code).
import Foundation

func pdQ(_ s: String) -> String {
    let d = try? JSONSerialization.data(withJSONObject: s, options: .fragmentsAllowed)
    return d.flatMap { String(data: $0, encoding: .utf8) } ?? "\"\""
}

func pdEmit(_ t: String, _ body: String) {
    let n = ProcessInfo.processInfo.environment["PADDOCK_TINKER_NONCE"] ?? ""
    print("{\"t\":\"\(t)\",\(body),\"n\":\(pdQ(n))}")
    fflush(stdout)
}

func pdNode(_ v: Any, _ d: Int) -> String {
    let type = String(describing: Swift.type(of: v))
    if let b = v as? Bool, type == "Bool" { return "{\"k\":\"bool\",\"v\":\(b)}" }
    if type.hasPrefix("Int") || type.hasPrefix("UInt") { if Int64("\(v)") != nil { return "{\"k\":\"int\",\"v\":\(v)}" } }
    if let f = v as? Double { return f.isFinite ? "{\"k\":\"float\",\"v\":\(f)}" : "{\"k\":\"float\",\"v\":null,\"repr\":\"\(f)\"}" }
    if let s = v as? String { return "{\"k\":\"string\",\"v\":\(pdQ(String(s.prefix(20000)))),\"len\":\(s.count),\"truncated\":\(s.count > 20000)}" }
    if let x = v as? Date { let iso = ISO8601DateFormatter().string(from: x); return "{\"k\":\"datetime\",\"class\":\"Date\",\"iso\":\(pdQ(iso)),\"human\":\(pdQ("\(x)"))}" }
    let m = Mirror(reflecting: v)
    if m.displayStyle == .optional {
        if let c = m.children.first { return pdNode(c.value, d) }
        return "{\"k\":\"null\"}"
    }
    if d >= 6 { return "{\"k\":\"depth\",\"class\":\(pdQ(type))}" }
    switch m.displayStyle {
    case .collection, .set, .tuple:
        let items = m.children.prefix(200).enumerated().map { "{\"key\":\($0.offset),\"value\":\(pdNode($0.element.value, d + 1))}" }
        return "{\"k\":\"array\",\"len\":\(m.children.count),\"list\":true,\"items\":[\(items.joined(separator: ","))]}"
    case .dictionary:
        let items = m.children.prefix(200).map { c -> String in
            let pair = Array(Mirror(reflecting: c.value).children)
            return "{\"key\":\(pdQ("\(pair[0].value)")),\"value\":\(pdNode(pair[1].value, d + 1))}"
        }
        return "{\"k\":\"array\",\"len\":\(m.children.count),\"list\":false,\"items\":[\(items.joined(separator: ","))]}"
    case .struct, .class:
        let props = m.children.prefix(200).map { "{\"name\":\(pdQ($0.label ?? "?")),\"vis\":\"public\",\"value\":\(pdNode($0.value, d + 1))}" }
        return "{\"k\":\"object\",\"class\":\(pdQ(type)),\"id\":\"\",\"props\":[\(props.joined(separator: ","))]}"
    default:
        let s = String(describing: v)
        return "{\"k\":\"string\",\"v\":\(pdQ(s)),\"len\":\(s.count),\"class\":\(pdQ(type))}"
    }
}

func pdResult<T>(_ line: Int, _ v: T) {
    if T.self != Void.self { pdEmit("result", "\"line\":\(line),\"value\":\(pdNode(v, 0))") }
}

func dump(_ v: Any, line: Int = #line) {
    pdEmit("dump", "\"line\":\(line),\"value\":\(pdNode(v, 0))")
}

func pdBegin() { pdEmit("start", "\"driver\":\"plain\",\"language\":\"swift\",\"runtime\":\"Swift\"") }
func pdEnd() { pdEmit("end", "\"ms\":0,\"memory_peak\":0,\"queries\":0,\"ok\":true") }
