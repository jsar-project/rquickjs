use super::raw::RawRuntime;
use crate::{qjs, util::catch_unwind};
use alloc::boxed::Box;
use core::{ffi::c_void, panic::AssertUnwindSafe};

/// Optional time sources for a single runtime. Omitted callbacks use QuickJS defaults.
///
/// Install before creating contexts so that `performance.timeOrigin` and
/// `performance.now()` use the same clock. Callbacks must not re-enter the
/// runtime or panic. If a panic is caught, the callback returns zero.
#[derive(Default)]
pub struct HostHooks {
    /// Wall clock in microseconds since the Unix epoch, used by `Date`.
    pub date_now_us: Option<Box<dyn Fn() -> i64 + Send>>,
    /// Monotonic clock in nanoseconds, used by `performance`.
    pub hrtime_ns: Option<Box<dyn Fn() -> u64 + Send>>,
    /// Seconds east of UTC at the supplied Unix second, strictly within ±24 hours.
    pub timezone_offset_seconds: Option<Box<dyn Fn(i64) -> i32 + Send>>,
}

impl RawRuntime {
    pub(crate) fn set_host_hooks(&mut self, hooks: HostHooks) {
        // The runtime lock protects the table in Opaque for the duration of each
        // call. QuickJS copies the function pointers and borrows the stable cell.
        unsafe extern "C" fn date_now_us(ptr: *mut c_void) -> i64 {
            let hooks = &*ptr.cast::<HostHooks>();
            catch_unwind(AssertUnwindSafe(|| hooks.date_now_us.as_ref().unwrap()()))
                .unwrap_or_default()
        }

        unsafe extern "C" fn hrtime_ns(ptr: *mut c_void) -> u64 {
            let hooks = &*ptr.cast::<HostHooks>();
            catch_unwind(AssertUnwindSafe(|| hooks.hrtime_ns.as_ref().unwrap()()))
                .unwrap_or_default()
        }

        unsafe extern "C" fn timezone_offset_seconds(ptr: *mut c_void, seconds: i64) -> i32 {
            let hooks = &*ptr.cast::<HostHooks>();
            catch_unwind(AssertUnwindSafe(|| {
                hooks.timezone_offset_seconds.as_ref().unwrap()(seconds)
            }))
            .unwrap_or_default()
        }

        let table = qjs::JSHostHooks {
            date_now_us: hooks.date_now_us.as_ref().map(|_| date_now_us as _),
            hrtime_ns: hooks.hrtime_ns.as_ref().map(|_| hrtime_ns as _),
            timezone_offset_seconds: hooks
                .timezone_offset_seconds
                .as_ref()
                .map(|_| timezone_offset_seconds as _),
        };
        let slot = &self.get_opaque().host_hooks;
        let previous = slot.replace(hooks);
        unsafe {
            qjs::JS_SetHostHooks(self.rt.as_ptr(), &table, slot.as_ptr().cast());
        }
        drop(previous);
    }
}

#[cfg(test)]
mod tests {
    use super::HostHooks;
    use crate::{Context, Runtime};
    use std::sync::Arc;

    #[test]
    fn separate_clocks_and_time_zones() {
        let east = Runtime::new().unwrap();
        let west = Runtime::new().unwrap();
        let offset = Arc::new(8 * 3600);
        let captured = offset.clone();
        east.set_host_hooks(HostHooks {
            date_now_us: Some(Box::new(|| 1_234_567)),
            hrtime_ns: Some(Box::new(|| 42_000_000)),
            timezone_offset_seconds: Some(Box::new(move |_| *captured)),
        });
        west.set_host_hooks(HostHooks {
            timezone_offset_seconds: Some(Box::new(|_| -5 * 3600)),
            ..Default::default()
        });
        Context::full(&east).unwrap().with(|ctx| {
            assert_eq!(ctx.eval::<i32, _>("Date.now()").unwrap(), 1234);
            assert_eq!(ctx.eval::<i32, _>("performance.timeOrigin").unwrap(), 42);
            assert_eq!(ctx.eval::<i32, _>("new Date(0).getHours()").unwrap(), 8);
        });
        Context::full(&west).unwrap().with(|ctx| {
            assert_eq!(ctx.eval::<i32, _>("new Date(0).getHours()").unwrap(), 19);
        });
        east.set_host_hooks(HostHooks::default());
        assert_eq!(Arc::strong_count(&offset), 1);
    }
}
