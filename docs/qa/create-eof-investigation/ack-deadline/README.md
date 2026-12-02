# Legacy completion ACK deadline follow-up

A deterministic regression reproduces a current defect: after the complete
payload arrives, storage consumes the receive deadline and the completion
write fails with TimedOut. The extracted transport helper is the exact path
called by FreshFixture after its unchanged boot/ownership/offset admission.
The storage callback injects 80 ms work after receipt against a 50 ms receive
budget; it does not emulate disk performance or the historical incident.

Before the fix the test failed in 0.496 s with the correlated completion-write
TimedOut. After the fix both success and storage rejection reach the peer
(0.658 s including cleanup). A stalled payload still times out before storage
(0.027 s). Each case ran under the enforced 15 s runner; no timeout or cleanup
failure. Linux ARM64 release cross-build passed; this is not Linux runtime QA.

The fix starts a separate two-second reply window **after** storage returns,
matching ordinary layer operations. Payload bounds/deadline, storage outcome,
wire format, integrity and durability are unchanged. The host still enforces
its independent two-second overall upload deadline: this cannot make arbitrary
storage stalls succeed. No retry was added. No user-visible UI was changed.

The original historical EOF remains unresolved. Its retained receipt does not
identify the failed request, storage duration or guest completion-write error.
This regression proves the current mechanism, not its occurrence in that run.
