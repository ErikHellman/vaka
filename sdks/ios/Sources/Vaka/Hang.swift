import Foundation
import VakaNative
#if !canImport(Darwin)
import CoreFoundation
#endif

/// Detects app hangs: a watchdog thread pings the main thread and, when the ping is not answered
/// within `threshold`, samples the main thread's stack and reports it once per hang.
///
/// The ping goes to the main queue and to the main run loop, and either answer will do. The main
/// queue runs one block at a time: a modal panel opened inside a main-queue block keeps the queue
/// waiting until the user closes it, while its nested run loop serves the user all along.
final class HangWatchdog {
    let threshold: TimeInterval
    private let isPaused: () -> Bool
    private let isIdle: () -> Bool
    private let onHang: (Sample) -> Void
    private let onRecover: (TimeInterval) -> Void
    private let lock = NSLock()
    private var running = false
    private let ping = Ping()
    /// Unanswered pings that were not hangs, since the last report: the run loop was waiting for events.
    private var idleTimeouts = 0

    /// The main thread at the moment a hang was found.
    struct Sample {
        /// Interrupted instruction first. Empty when the main thread did not run the sampler.
        let addrs: [UInt64]
        /// Unanswered pings since the last report that were not reported, as the main thread was idle.
        let idleTimeouts: Int
    }

    init(threshold: TimeInterval, isPaused: @escaping () -> Bool,
         isIdle: @escaping () -> Bool = HangWatchdog.mainThreadIsIdle,
         onHang: @escaping (Sample) -> Void, onRecover: @escaping (TimeInterval) -> Void) {
        self.threshold = threshold
        self.isPaused = isPaused
        self.isIdle = isIdle
        self.onHang = onHang
        self.onRecover = onRecover
    }

    /// Call on the main thread if possible; otherwise the sampler is installed on the next main-queue turn.
    func start() {
        if Thread.isMainThread {
            _ = vaka_sampler_install_main_thread()
        } else {
            DispatchQueue.main.async { _ = vaka_sampler_install_main_thread() }
        }
        lock.lock()
        defer { lock.unlock() }
        guard !running else { return }
        running = true
        let t = Thread { [weak self] in self?.run() }
        t.name = "se.hellsoft.vaka.hang-watchdog"
        t.qualityOfService = .utility
        t.start()
    }

    func stop() {
        lock.lock()
        running = false
        lock.unlock()
    }

    private var isRunning: Bool {
        lock.lock()
        defer { lock.unlock() }
        return running
    }

    private func run() {
        // Between pings: short enough to notice a hang soon after it starts, long enough to stay cheap.
        let idle = min(0.5, threshold / 2)
        while isRunning {
            if isPaused() {
                Thread.sleep(forTimeInterval: idle)
                continue
            }
            var sent = DispatchTime.now()
            let answered = ping.send()
            var isHang = true
            while answered.wait(timeout: sent + threshold) == .timedOut {
                // A paused debugger or a suspended app looks like a hang; neither is one.
                if !isRunning || isPaused() || HangWatchdog.debuggerAttached() {
                    answered.wait()
                    isHang = false
                    break
                }
                // Nothing in the app blocks a main thread that waits for events: the system gave it
                // no time to run (App Nap, a machine under load). Look again after another threshold.
                if isIdle() {
                    idleTimeouts += 1
                    sent = .now()
                    continue
                }
                break
            }
            // Answered in the end, by an idle main thread or a resumed app (or at once, usually).
            if !isHang || ping.isAnswered {
                Thread.sleep(forTimeInterval: idle)
                continue
            }
            onHang(Sample(addrs: HangWatchdog.sampleMainThread(until: { self.ping.isAnswered }), idleTimeouts: idleTimeouts))
            idleTimeouts = 0
            answered.wait()
            let elapsed = Double(DispatchTime.now().uptimeNanoseconds - sent.uptimeNanoseconds) / 1e9
            onRecover(elapsed)
        }
    }

    /// Whether the main run loop waits for the next event of the user, in the app or in a panel or a
    /// menu. In any other mode it waits for something of the app's own, and the user can do nothing.
    static func mainThreadIsIdle() -> Bool {
        guard let loop = CFRunLoopGetMain(), CFRunLoopIsWaiting(loop), let mode = CFRunLoopCopyCurrentMode(loop) else { return false }
        return userModes.contains(modeName(mode))
    }

    private static let userModes: Set<String> = [
        "kCFRunLoopDefaultMode", "NSModalPanelRunLoopMode", "NSEventTrackingRunLoopMode", "UITrackingRunLoopMode",
    ]

    /// Up to `attempts` tries: a main thread that is deep in the kernel or gets no CPU time answers late.
    static func sampleMainThread(attempts: Int = 5, until isAnswered: () -> Bool = { false }) -> [UInt64] {
        let cap = Int(VAKA_SAMPLE_MAX_FRAMES)
        let buf = UnsafeMutablePointer<UInt>.allocate(capacity: cap)
        defer { buf.deallocate() }
        for attempt in 0..<max(1, attempts) {
            // After the main thread answered, its stack no longer shows the hang.
            if attempt > 0 && isAnswered() { break }
            let n = Int(vaka_sample_main_thread(buf, Int32(cap), 200))
            if n > 0 { return (0..<n).map { UInt64(buf[$0]) } }
        }
        return []
    }

    static func debuggerAttached() -> Bool {
        #if canImport(Darwin)
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.stride
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()]
        guard sysctl(&mib, 4, &info, &size, nil, 0) == 0 else { return false }
        return (info.kp_proc.p_flag & P_TRACED) != 0
        #else
        return false
        #endif
    }
}

/// Asks the main thread for a sign of life, through the main queue and through the main run loop.
/// At most one block of each kind waits at any time, however long one of them is not served.
private final class Ping: @unchecked Sendable {
    private let lock = NSLock()
    private var answer = DispatchSemaphore(value: 0)
    private var answered = true
    private var inQueue = false
    private var inRunLoop = false

    /// Starts a new round. The semaphore is signalled when the main thread runs either block.
    func send() -> DispatchSemaphore {
        lock.lock()
        let round = DispatchSemaphore(value: 0)
        answer = round
        answered = false
        let needsQueue = !inQueue, needsRunLoop = !inRunLoop
        inQueue = true
        inRunLoop = true
        lock.unlock()
        if needsQueue {
            DispatchQueue.main.async { self.ran { self.inQueue = false } }
        }
        if needsRunLoop {
            // The common modes include those of modal panels and of tracking (menus, scrolling).
            let loop = CFRunLoopGetMain()
            CFRunLoopPerformBlock(loop, HangWatchdog.commonModes) { self.ran { self.inRunLoop = false } }
            CFRunLoopWakeUp(loop)
        }
        return round
    }

    var isAnswered: Bool {
        lock.lock()
        defer { lock.unlock() }
        return answered
    }

    /// On the main thread. A block of an earlier round answers the current one too: the main thread runs.
    private func ran(_ done: () -> Void) {
        lock.lock()
        done()
        let first = !answered
        answered = true
        let round = answer
        lock.unlock()
        if first { round.signal() }
    }
}

extension HangWatchdog {
    #if canImport(Darwin)
    fileprivate static var commonModes: CFTypeRef { CFRunLoopMode.commonModes.rawValue }
    fileprivate static func modeName(_ mode: CFRunLoopMode) -> String { mode.rawValue as String }
    #else
    fileprivate static var commonModes: CFTypeRef { kCFRunLoopCommonModes }
    fileprivate static func modeName(_ mode: CFString) -> String {
        var buf = [CChar](repeating: 0, count: 128)
        guard CFStringGetCString(mode, &buf, buf.count, CFStringBuiltInEncodings.UTF8.rawValue) else { return "" }
        return String(cString: buf)
    }
    #endif
}
