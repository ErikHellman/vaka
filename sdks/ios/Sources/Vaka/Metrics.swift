import Foundation

extension Vaka {
    /// Custom metrics: counters, gauges, distributions and sets, aggregated in memory and sent as
    /// `metric` items every `Options.metricsFlushInterval` (default 10 s), on `Vaka.flush()` and when
    /// the app goes to the background. See docs/metrics.md for the wire format.
    ///
    /// ```swift
    /// Vaka.metrics.count("checkout.completed", tags: ["region": "eu"])
    /// Vaka.metrics.gauge("queue.depth", Double(queue.count))
    /// Vaka.metrics.distribution("image.decode", ms, unit: "millisecond")
    /// Vaka.metrics.set("active.accounts", accountId)
    /// let feed = try await Vaka.metrics.timing("feed.load") { try await api.loadFeed() }
    /// ```
    ///
    /// Names are 1-200 characters of letters, digits and `_ . - / :`; invalid names are dropped.
    /// Keep tags (at most 20) low-cardinality: no user ids or raw URLs. Thread-safe; does nothing
    /// until `start` has been called.
    public static let metrics = Metrics()

    /// The type of `Vaka.metrics`.
    public struct Metrics: Sendable {
        init() {}

        /// Add `value` (default 1) to a counter.
        public func count(_ name: String, _ value: Double = 1, tags: [String: String] = [:], unit: String? = nil) {
            Vaka.client?.metrics.add(.counter, name, value: value, tags: tags, unit: unit)
        }

        /// Record the current value of something (queue depth, memory, open connections).
        public func gauge(_ name: String, _ value: Double, tags: [String: String] = [:], unit: String? = nil) {
            Vaka.client?.metrics.add(.gauge, name, value: value, tags: tags, unit: unit)
        }

        /// Record one sample of a distribution (latency, size); percentiles are computed server-side.
        public func distribution(_ name: String, _ value: Double, tags: [String: String] = [:], unit: String? = nil) {
            Vaka.client?.metrics.add(.distribution, name, value: value, tags: tags, unit: unit)
        }

        /// Count unique members (account ids, tenants). Members are hashed by Vaka, never stored.
        public func set(_ name: String, _ value: String, tags: [String: String] = [:], unit: String? = nil) {
            Vaka.client?.metrics.add(.set, name, member: value, tags: tags, unit: unit)
        }

        /// Count unique numeric members. Members are hashed by Vaka, never stored.
        public func set(_ name: String, _ value: Int, tags: [String: String] = [:], unit: String? = nil) {
            set(name, String(value), tags: tags, unit: unit)
        }

        /// Run `body` and record its duration in milliseconds as a distribution with unit `millisecond`.
        @discardableResult
        public func timing<T>(_ name: String, tags: [String: String] = [:], _ body: () throws -> T) rethrows -> T {
            let start = DispatchTime.now().uptimeNanoseconds
            defer { record(name, since: start, tags: tags) }
            return try body()
        }

        /// Await `body` and record its duration in milliseconds as a distribution with unit `millisecond`.
        @discardableResult
        public func timing<T>(_ name: String, tags: [String: String] = [:], _ body: () async throws -> T) async rethrows -> T {
            let start = DispatchTime.now().uptimeNanoseconds
            defer { record(name, since: start, tags: tags) }
            return try await body()
        }

        private func record(_ name: String, since start: UInt64, tags: [String: String]) {
            let ms = Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000
            distribution(name, ms, tags: tags, unit: "millisecond")
        }
    }
}

/// In-memory metric buffer: one entry per (kind, name, unit, tags). Counters add up, gauges keep
/// count/sum/min/max/last, distributions keep count/sum/min/max plus up to 1000 samples (reservoir),
/// sets keep up to 1000 unique members. Thread-safe.
final class MetricsAggregator {
    enum Kind: String { case counter, gauge, distribution, set }

    static let maxSamples = 1000
    static let maxKeys = 2000
    static let maxTags = 20
    static let maxTagValue = 200

    private struct Key: Hashable {
        let kind: Kind
        let name: String
        let unit: String?
        let tags: [String: String]
    }

    private struct Entry {
        var count = 0
        var sum = 0.0
        var min = Double.infinity
        var max = -Double.infinity
        var last = 0.0
        var values: [Double] = []
        var offered = 0
        var members: Set<String> = []
        var order: [String] = []
    }

    private let lock = NSLock()
    private var entries: [Key: Entry] = [:]
    private var keys: [Key] = []
    private var warned = false
    private let log: (String) -> Void

    init(log: @escaping (String) -> Void) {
        self.log = log
    }

    var count: Int {
        lock.lock(); defer { lock.unlock() }
        return entries.count
    }

    static func isValidName(_ name: String) -> Bool {
        guard !name.isEmpty, name.unicodeScalars.count <= 200 else { return false }
        return name.unicodeScalars.allSatisfy { c in
            (c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || (c >= "0" && c <= "9") || "_.-/:".unicodeScalars.contains(c)
        }
    }

    func add(_ kind: Kind, _ name: String, value: Double = 0, member: String? = nil, tags: [String: String], unit: String?) {
        guard MetricsAggregator.isValidName(name) else {
            warn("metric name \"\(name)\" is invalid (1-200 of letters, digits, _ . - / :); dropped")
            return
        }
        if kind != .set && !value.isFinite { return }
        let key = Key(kind: kind, name: name, unit: (unit?.isEmpty ?? true) ? nil : unit, tags: MetricsAggregator.normTags(tags))
        lock.lock()
        var e: Entry
        if let existing = entries[key] {
            e = existing
        } else {
            if entries.count >= MetricsAggregator.maxKeys {
                lock.unlock()
                warn("more than \(MetricsAggregator.maxKeys) metric series buffered; dropping new ones until the next flush")
                return
            }
            e = Entry()
            keys.append(key)
        }
        e.count += 1
        if kind == .set {
            if let m = member, e.members.count < MetricsAggregator.maxSamples, e.members.insert(m).inserted { e.order.append(m) }
        } else {
            e.sum += value
            e.min = Swift.min(e.min, value)
            e.max = Swift.max(e.max, value)
            e.last = value
            if kind == .distribution {
                e.offered += 1
                if e.values.count < MetricsAggregator.maxSamples {
                    e.values.append(value)
                } else {
                    let j = Int.random(in: 0..<e.offered)
                    if j < MetricsAggregator.maxSamples { e.values[j] = value }
                }
            }
        }
        entries[key] = e
        lock.unlock()
    }

    /// Take everything buffered as ingest items.
    func drain(release: String?, environment: String) -> [[String: Any]] {
        lock.lock()
        let taken = entries
        let order = keys
        entries = [:]
        keys = []
        lock.unlock()
        if taken.isEmpty { return [] }
        let ts = MetricsAggregator.timestamp(Date())
        return order.compactMap { k in
            guard let e = taken[k] else { return nil }
            var item: [String: Any] = [
                "type": "metric",
                "name": k.name,
                "kind": k.kind.rawValue,
                "timestamp": ts,
                "environment": environment,
            ]
            if let r = release, !r.isEmpty { item["release"] = r }
            if let u = k.unit { item["unit"] = u }
            if !k.tags.isEmpty { item["tags"] = k.tags }
            switch k.kind {
            case .counter:
                item["value"] = e.sum
            case .gauge:
                item["value"] = e.last
                item["count"] = e.count
                item["sum"] = e.sum
                item["min"] = e.min
                item["max"] = e.max
            case .distribution:
                item["values"] = e.values
                item["count"] = e.count
                item["sum"] = e.sum
                item["min"] = e.min
                item["max"] = e.max
            case .set:
                item["values"] = e.order
            }
            return item
        }
    }

    private func warn(_ msg: String) {
        lock.lock()
        let first = !warned
        warned = true
        lock.unlock()
        if first { log(msg) }
    }

    static func normTags(_ tags: [String: String]) -> [String: String] {
        if tags.isEmpty { return tags }
        var out: [String: String] = [:]
        for k in tags.keys.sorted().prefix(maxTags) { out[k] = String(tags[k]!.prefix(maxTagValue)) }
        return out
    }

    static func timestamp(_ d: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f.string(from: d)
    }
}
