//! Coalesce BuildKit, service lifecycle and macOS memory pressure events.
use dispatch2::{
    _dispatch_source_type_memorypressure, dispatch_source_memorypressure_flags_t as Flags,
    DispatchObject, DispatchRetained, DispatchSource,
};
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};

#[derive(Default)]
struct State {
    build: bool,
    services: bool,
    pressure: bool,
    elevated: bool,
    critical: bool,
    stopped: bool,
}

#[derive(Default)]
pub(super) struct Events {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, PartialEq)]
pub(super) struct Work {
    pub build: bool,
    pub services: bool,
    pub pressure: bool,
    pub critical: bool,
}

impl Events {
    pub(super) fn service_ready(&self) {
        self.state.lock().unwrap().services = true;
        self.changed.notify_one();
    }

    pub(super) fn idle(&self) {
        self.state.lock().unwrap().build = true;
        self.changed.notify_one();
    }

    fn pressure(&self, flags: usize) {
        let mut state = self.state.lock().unwrap();
        state.critical = flags & Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize != 0;
        // Recovery cancels only the pressure request. Keep any independent
        // service and builder notifications queued while the worker was busy.
        state.elevated =
            state.critical || flags & Flags::DISPATCH_MEMORYPRESSURE_WARN.0 as usize != 0;
        state.pressure = state.elevated;
        if state.pressure {
            self.changed.notify_one();
        }
    }

    pub(super) fn under_pressure(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.elevated && !state.stopped
    }

    pub(super) fn still_critical(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.critical && !state.stopped
    }

    pub(super) fn stop(&self) {
        self.state.lock().unwrap().stopped = true;
        self.changed.notify_one();
    }

    pub(super) fn wait(&self) -> Option<Work> {
        let mut state = self
            .changed
            .wait_while(self.state.lock().unwrap(), |state| {
                !state.stopped && !state.build && !state.services && !state.pressure
            })
            .unwrap();
        let pressure = std::mem::take(&mut state.pressure);
        (!state.stopped).then_some(Work {
            build: std::mem::take(&mut state.build) || pressure,
            services: std::mem::take(&mut state.services) || pressure,
            pressure,
            critical: state.critical,
        })
    }
}

struct Context {
    source: DispatchRetained<DispatchSource>,
    events: Arc<Events>,
}

pub(super) struct Monitor(DispatchRetained<DispatchSource>);

impl Monitor {
    pub(super) fn start(events: Arc<Events>) -> Self {
        extern "C" fn changed(ptr: *mut c_void) {
            // Dispatch serializes this callback with the cancellation handler.
            let ctx = unsafe { &*ptr.cast::<Context>() };
            ctx.events.pressure(ctx.source.data());
        }
        extern "C" fn cancelled(ptr: *mut c_void) {
            // The source owns exactly one context until its last callback exits.
            drop(unsafe { Box::from_raw(ptr.cast::<Context>()) });
        }
        let mask = Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0
            | Flags::DISPATCH_MEMORYPRESSURE_WARN.0
            | Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0;
        // The memory pressure source takes a zero handle and the system queue.
        let source = unsafe {
            DispatchSource::new(
                std::ptr::addr_of!(_dispatch_source_type_memorypressure).cast_mut(),
                0,
                mask as usize,
                None,
            )
        };
        let context = Box::new(Context {
            source: source.clone(),
            events,
        });
        unsafe { source.set_context(Box::into_raw(context).cast()) };
        source.set_event_handler_f(changed);
        source.set_cancel_handler_f(cancelled);
        source.activate();
        Self(source)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_events_coalesce_independently_of_buildkit() {
        let events = Events::default();
        events.service_ready();
        events.service_ready();
        let ready = events.wait().unwrap();
        assert!(ready.services && !ready.build && !ready.pressure);
        events.idle();
        let idle = events.wait().unwrap();
        assert!(idle.build && !idle.services);
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_WARN.0 as usize);
        let pressure = events.wait().unwrap();
        assert!(pressure.services && pressure.build && pressure.pressure);
    }

    #[test]
    fn recovery_cancels_unconsumed_pressure_but_preserves_lifecycle_events() {
        let events = Events::default();
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_WARN.0 as usize);
        events.service_ready();
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0 as usize);
        let ready = events.wait().unwrap();
        assert!(ready.services && !ready.build && !ready.pressure && !ready.critical);

        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize);
        events.idle();
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0 as usize);
        let idle = events.wait().unwrap();
        assert!(idle.build && !idle.services && !idle.pressure && !idle.critical);
    }

    #[test]
    fn pressure_can_end_between_service_requests() {
        let events = Events::default();
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_WARN.0 as usize);
        assert!(events.wait().unwrap().pressure);
        assert!(events.under_pressure());
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0 as usize);
        assert!(!events.under_pressure());
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize);
        assert!(events.under_pressure());
        events.stop();
        assert!(!events.under_pressure());
    }

    #[test]
    fn dequeued_critical_work_loses_release_authority_on_recovery_or_stop() {
        let events = Events::default();
        for level in [
            Flags::DISPATCH_MEMORYPRESSURE_WARN,
            Flags::DISPATCH_MEMORYPRESSURE_NORMAL,
        ] {
            events.pressure(Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize);
            assert!(events.wait().unwrap().critical);
            assert!(events.still_critical());
            events.pressure(level.0 as usize);
            assert!(!events.still_critical());
        }
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize);
        assert!(events.wait().unwrap().critical);
        events.stop();
        assert!(!events.still_critical());
    }

    #[test]
    fn critical_pressure_persists_until_recovery_and_shutdown_wins() {
        let events = Events::default();
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_WARN.0 as usize);
        assert_eq!(events.wait().map(|work| work.critical), Some(false));
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 as usize);
        assert_eq!(events.wait().map(|work| work.critical), Some(true));
        events.idle();
        assert_eq!(events.wait().map(|work| work.critical), Some(true));
        events.pressure(Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0 as usize);
        events.idle();
        assert_eq!(events.wait().map(|work| work.critical), Some(false));
        events.idle();
        events.stop();
        assert_eq!(events.wait(), None);
    }
}
