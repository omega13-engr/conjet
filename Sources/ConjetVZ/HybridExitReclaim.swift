import Foundation
import os

/// Owned by one VM under the lifecycle lock. A single bounded request may
/// run off the Docker event thread. No polling or guest agent is needed.
struct HybridExitReclaim {
    // Four 4 KiB guest pages make one 16 KiB Apple silicon page, the
    // smallest range Hybrid can safely return to the host.
    static let reportingOrder = 2

    var readyMiB: Int?
    private var lastCheck: TimeInterval?
    private var pending: DispatchSourceTimer?
    private let inFlight = DispatchGroup()
    private let largeExitDelay: DispatchTimeInterval
    private let followUpDelay: DispatchTimeInterval
    private struct State {
        var compacted = false
        var awaitingFollowUp = false
    }
    private let state = OSAllocatedUnfairLock(initialState: State())

    init(largeExitDelay: DispatchTimeInterval = .seconds(2), followUpDelay: DispatchTimeInterval = .seconds(120)) {
        self.largeExitDelay = largeExitDelay
        self.followUpDelay = followUpDelay
    }

    mutating func schedule(
        residentMiB: Int, now: TimeInterval = ProcessInfo.processInfo.systemUptime,
        currentResidentMiB: (@Sendable () -> Int?)? = nil,
        work: @escaping @Sendable () -> Bool
    ) {
        guard let readyMiB, residentMiB - readyMiB >= 128 else { return }
        // Large containers can fragment the guest again before the usual
        // cooldown expires. Retry sooner only after confirmed compaction
        // and another high-RSS exit. Skips and failures restore the normal rate.
        let state = self.state
        let large = residentMiB - readyMiB >= 512
        let accepted = state.withLock { [lastCheck, pending, inFlight] value in
            let cooldown: TimeInterval = large && value.compacted ? 10 : 30
            guard lastCheck.map({ now - $0 >= cooldown }) ?? true else { return false }
            // A newer exit can replace a deferred check, never a running one.
            if value.awaitingFollowUp {
                pending?.cancel()
                value.awaitingFollowUp = false
            } else if inFlight.wait(timeout: .now()) != .success {
                return false
            }
            return true
        }
        guard accepted else { return }
        lastCheck = now
        // Docker emits die before removing the writable layer. For a large
        // exit, give Linux a page-reporting interval to release and coalesce
        // free pages before sampling fragmentation.
        let timer = DispatchSource.makeTimerSource(queue: .global(qos: .utility))
        inFlight.enter()
        timer.setEventHandler { [followUpDelay] in
            let followUp = state.withLock { value -> Bool? in
                guard !timer.isCancelled else { return nil }
                defer { value.awaitingFollowUp = false }
                return value.awaitingFollowUp
            }
            guard let followUp else { return }
            // The first pass already returned much of the excess. Use a
            // lower stop threshold while retaining both guest-side guards.
            if followUp && (currentResidentMiB?() ?? 0) - readyMiB < 64 {
                timer.cancel()
                return
            }
            let result = work()
            state.withLock { value in
                value.compacted = result
                // Guest services can release their heaps minutes after exit.
                // Recheck once, only after confirmed large-exit compaction.
                if large && result && !followUp && currentResidentMiB != nil && !timer.isCancelled {
                    value.awaitingFollowUp = true
                    timer.schedule(deadline: .now() + followUpDelay)
                } else {
                    timer.cancel()
                }
            }
        }
        // Cancellation skips the delay but still drains an executing request.
        timer.setCancelHandler { [inFlight] in inFlight.leave() }
        timer.schedule(deadline: large ? .now() + largeExitDelay : .now())
        pending = timer
        timer.activate()
    }

    func cancel() {
        pending?.cancel()
    }

    func finish() -> Bool {
        cancel()
        return inFlight.wait(timeout: .now() + 2) == .success
    }

    // Ubuntu x86_64 has 4 KiB pages. Ask Linux to compact at most one
    // node, with at least 512 MiB free on that node and 128 MiB of it
    // in blocks below 2 MiB. Only virtio reports transfer page ownership.
    static let script = #"""
        eligible_node() {
            grep -qx 20 /proc/sys/vm/compaction_proactiveness || return 1
            grep -qx \#(reportingOrder) /sys/module/page_reporting/parameters/page_reporting_order || return 1
            awk -v retry="$1" '
                $1 == "Node" && $2 ~ /^[0-9]+,$/ && $3 == "zone" {
                    id = substr($2, 1, length($2) - 1)
                    pages = 1
                    for (i = 5; i <= NF; ++i) {
                        if ($i !~ /^[0-9]+$/) exit 1
                        total[id] += $i * pages
                        if (pages < 512) small[id] += $i * pages
                        if (pages < 32) fragmented[id] += $i * pages
                        pages *= 2
                    }
                }
                END {
                    for (id in total) {
                        if (small[id] < 32768 || total[id] < 131072) continue
                        if (length(retry) && (id != retry || fragmented[id] < 8192)) continue
                        if (small[id] > most || (small[id] == most && id + 0 < chosen + 0)) {
                            chosen = id
                            most = small[id]
                        }
                    }
                    if (most) print chosen
                }
            ' /proc/buddyinfo
        }
        node=$(eligible_node '') || exit 0
        case "$node" in ''|*[!0-9]*) exit 0 ;; esac
        trigger="/sys/devices/system/node/node${node}/compact"
        test -w "$trigger" || exit 0
        echo 1 > "$trigger"
        # Give the guest time to drain pending frees. A back-to-back pass
        # can miss pages that arrive just after the first compaction.
        # Only retry if the same node still has 32 MiB below 128 KiB.
        sleep 0.5
        if again=$(eligible_node "$node") && [ "$again" = "$node" ]; then
            echo 1 > "$trigger"
        fi
        echo compacted
        """#
}
