import ConjetCore
import Darwin
import Foundation
import os

/// One read-only BuildKit subscription owned by the running QEMU session.
/// The helper never sits between Docker clients and the guest socket.
final class QEMUBuildReclaim {
    private let process = Process()
    private let lifetime = Pipe()
    private let finished = DispatchGroup()
    private let notifications: DispatchSourceRead

    struct Batch {
        private var baselineMiB: Int?

        // At most one action per batch. A newer start supersedes any
        // cancellation still buffered on the pipe.
        mutating func consume(_ data: [UInt8], footprint: () -> Int?) -> Int? {
            var growth: Int?
            for byte in data {
                growth = nil
                if byte == UInt8(ascii: "+") {
                    baselineMiB = footprint()
                    continue
                }
                if byte == UInt8(ascii: "!"), let baselineMiB, let current = footprint() {
                    growth = max(0, current - baselineMiB)
                }
                baselineMiB = nil
            }
            return growth
        }
    }

    init(
        helper: URL, socket: URL, prepare: @escaping @Sendable () -> Void,
        footprint: @escaping @Sendable () -> Int?,
        reclaim: @escaping @Sendable (Int) -> Void
    ) throws {
        let output = Pipe()
        process.executableURL = helper
        process.arguments = ["--watch", socket.path]
        process.environment = ["PATH": "/usr/bin:/bin"]
        process.standardInput = lifetime
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        let handle = output.fileHandleForReading
        let queue = DispatchQueue(label: "dev.conjet.qemu.build-exit", qos: .utility)
        notifications = DispatchSource.makeReadSource(fileDescriptor: handle.fileDescriptor, queue: queue)
        let batch = OSAllocatedUnfairLock(initialState: Batch())
        let source = notifications
        source.setEventHandler {
            var bytes = [UInt8](repeating: 0, count: 256)
            let count = Darwin.read(handle.fileDescriptor, &bytes, bytes.count)
            guard count > 0 else {
                if count == 0 || errno != EINTR { source.cancel() }
                return
            }
            let input = Array(bytes.prefix(count))
            guard !source.isCancelled,
                let growth = batch.withLock({ $0.consume(input, footprint: footprint) })
            else { return }
            reclaim(growth)
        }
        finished.enter()
        source.setCancelHandler { [finished] in
            try? handle.close()
            finished.leave()
        }
        source.activate()
        finished.enter()
        process.terminationHandler = { [finished] _ in finished.leave() }
        do {
            try process.run()
        } catch {
            finished.leave()
            source.cancel()
            throw error
        }
        // One boot-scoped operation on the same serial queue as exit
        // reclaim. Shutdown drains it before this profile can be reused.
        queue.async(group: finished) {
            if !source.isCancelled { prepare() }
        }
    }

    var isRunning: Bool { process.isRunning }

    func cancel() {
        notifications.cancel()
        try? lifetime.fileHandleForWriting.close()
    }

    func finish() -> Bool {
        cancel()
        if finished.wait(timeout: .now() + 1) == .success { return true }
        if process.isRunning { process.terminate() }
        return finished.wait(timeout: .now() + 4) == .success
    }

    deinit { cancel() }

    // Prompt the custom kernel to drain per-CPU frees even for small builds.
    // Linux chooses reclaim victims. Bound its clean file budget by *both*
    // the change in this VM's footprint and the inactive file surplus. Never
    // drop all caches, swap out anonymous pages, or delete BuildKit data.
    static func script(growthMiB: Int, reserveMiB: Int) -> String {
        #"""
        trigger=/sys/module/page_reporting/parameters/report_trigger
        report() {
            if [ -w "$trigger" ]; then echo 1 > "$trigger"; fi
        }
        report
        cg=/sys/fs/cgroup
        budget=\#(min(max(0, growthMiB), 4096))
        if [ "$budget" -ge 32 ] && [ -w "$cg/memory.reclaim" ] && [ -r "$cg/memory.stat" ]; then
            # The direct-boot guest puts Docker in the root cgroup. Leave
            # the cache alone while other containers have populated groups.
            for group in "$cg"/*/cgroup.events; do
                if [ -r "$group" ] && grep -qx 'populated 1' "$group"; then exit 0; fi
            done
            amount=$(awk -v budget="$budget" -v reserve=\#(max(0, reserveMiB)) '
                $1 == "inactive_file" { cold = $2 }
                $1 == "file_dirty" || $1 == "file_writeback" { busy += $2 }
                END {
                    available = int((cold - busy) / 1048576) - reserve
                    print (available < budget ? available : budget)
                }
            ' "$cg/memory.stat")
            if [ "$amount" -ge 32 ]; then
                printf '%s swappiness=0\n' "$((amount * 1048576))" > "$cg/memory.reclaim" || :
                report
            fi
        fi
        """#
    }
}
