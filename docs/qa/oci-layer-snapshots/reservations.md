# Preparation reservation component

The scheduler admits at most two independent jobs and reserves aggregate transfer buffers within 32 MiB. Admission can reduce to one worker under memory pressure. Duplicate content keys wait on the same result; failed or abandoned owners propagate failure and release both slot and buffer reservations. Waiting observes cancellation and a monotonic deadline. No content I/O executes while the scheduler state is locked.

Three focused cases passed in 0.011 seconds including setup and cleanup: simultaneous independent jobs and duplicate-result sharing; pressure/deadline/cancellation/buffer bounds; and abandoned-owner notification. No timeout or remaining process group. This component is connected to authenticated transfers and snapshot preparation in the subsequent integration increment; these tests alone do not establish runtime concurrency or end-to-end cancellation.
