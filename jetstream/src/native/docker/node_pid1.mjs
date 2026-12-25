import { isMainThread } from 'node:worker_threads';

// Node normally restores the default signal disposition and re-raises
// SIGTERM. Linux ignores the default disposition for namespace init.
if (isMainThread && process.pid === 1 && process.listenerCount('SIGTERM') === 0) {
    let claimed = false;
    function terminate() {
        if (!claimed && process.listenerCount('SIGTERM') === 1) process.exit(143);
    }
    function handOff(name) {
        if (name !== 'SIGTERM') return;
        claimed = true;
        process.off('newListener', handOff);
        // newListener fires before insertion. Keep the signal watcher alive
        // until Node has installed the application's own listener.
        queueMicrotask(() => process.off('SIGTERM', terminate));
    }
    process.on('SIGTERM', terminate);
    process.on('newListener', handOff);
}
