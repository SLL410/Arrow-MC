//! The native plugin boundary: a C-ABI vtable whose data arguments are [`abi`](crate::abi) frames.
//!
//! * Input slices are valid only during the call.
//! * Legacy output is copied through the caller's [`ArrowWriteFn`], so memory never crosses allocators.
//! * Optional state-aware events reserve bounded caller-owned storage; no foreign allocator frees it.
//! * Every plugin-side function catches panics and returns [`ARROW_ERR_PANIC`]; a panic that reached
//!   an `extern "C"` frame would abort the whole server.
//!
//! A native plugin runs inside the server process with all its rights. Load only trusted ones.

use std::ffi::c_void;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use crate::abi::codec::{self, HEADER_LEN, MAX_PAYLOAD};
use crate::abi::{
    ABI_MAJOR, ABI_MINOR, EventReply, FrameBuffer, HostQuery, HostReply, SCHEMA_HASH,
};
use crate::plugin::{ContextFault, EventAction, HostQueryPort, PluginContext, PluginEntry};
use crate::types::{EventContextState, EventPhase, EventPriority};

pub const ARROW_OK: i32 = 0;
/// A null or malformed argument.
pub const ARROW_ERR_INVALID: i32 = -1;
/// The plugin panicked. Nothing the call queued may be used.
pub const ARROW_ERR_PANIC: i32 = -2;
/// A frame could not be encoded or decoded.
pub const ARROW_ERR_CODEC: i32 = -3;
/// The host could not answer a query.
pub const ARROW_ERR_HOST: i32 = -4;
/// The plugin refused the call and wrote the reason as UTF-8.
pub const ARROW_ERR_REFUSED: i32 = -5;

/// Name of the one symbol a plugin exports: `extern "C" fn() -> *const ArrowPluginVTable`.
pub const ENTRY_SYMBOL: &str = "arrow_plugin_vtable";

/// Longest output one call may write.
pub const MAX_OUTPUT: usize = HEADER_LEN + MAX_PAYLOAD;

/// Version of the host-owned allocation/query interface for the optional event tail.
/// The existing event/command frame ABI version and schema hash are unchanged.
pub const HOST_EVENT_ABI_MAJOR: u16 = 1;
pub const HOST_EVENT_ABI_MINOR: u16 = 0;

// Shape checks are not provenance checks: native callers remain responsible
// for valid readable/writable allocations and exclusive callback lifetimes.
fn range_end(addr: usize, len: usize) -> Option<usize> {
    if len > isize::MAX as usize {
        return None;
    }
    addr.checked_add(len)
}
fn ranges_disjoint(a: usize, a_len: usize, b: usize, b_len: usize) -> bool {
    let (Some(a_end), Some(b_end)) = (range_end(a, a_len), range_end(b, b_len)) else {
        return false;
    };
    a_len == 0 || b_len == 0 || a_end <= b || b_end <= a
}
fn valid_typed_ptr<T>(p: *const T) -> bool {
    !p.is_null() && p.is_aligned() && range_end(p.addr(), size_of::<T>()).is_some()
}

/// Borrowed bytes.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ArrowSlice {
    pub ptr: *const u8,
    pub len: usize,
}

impl ArrowSlice {
    #[must_use]
    pub const fn new(bytes: &[u8]) -> Self {
        Self {
            ptr: bytes.as_ptr(),
            len: bytes.len(),
        }
    }

    /// The bytes, or `None` for a null pointer with a length or an impossible length.
    ///
    /// # Safety
    /// A non-null `ptr` must be readable for `len` bytes, unchanged, for all of `'a`.
    #[must_use]
    pub unsafe fn bytes<'a>(self) -> Option<&'a [u8]> {
        if self.len == 0 {
            return Some(&[]);
        }
        if self.ptr.is_null() || range_end(self.ptr.addr(), self.len).is_none() {
            return None;
        }
        // SAFETY: non-null and small enough; the caller vouches for the rest.
        Some(unsafe { std::slice::from_raw_parts(self.ptr, self.len) })
    }
}

/// Appends `len` bytes at `ptr` to the output behind `ctx`. Returns [`ARROW_OK`] or an error.
pub type ArrowWriteFn = extern "C" fn(ctx: *mut c_void, ptr: *const u8, len: usize) -> i32;

/// Answers the query frame `req` by writing one reply frame.
pub type ArrowHostQueryFn = extern "C" fn(
    ctx: *mut c_void,
    req: ArrowSlice,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32;

/// Fixed legacy prefix of the vtable export. It lives as long as the library is loaded.
///
/// `instance` is what `create` returned. The host never calls two functions of one instance at the
/// same time, and never calls one after `destroy`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ArrowPluginVTable {
    /// Size of this struct as the plugin knows it. Fields are only ever appended.
    pub struct_size: usize,
    pub abi_major: u16,
    pub abi_minor: u16,
    pub schema_hash: u32,
    /// Returns null on failure.
    pub create: Option<extern "C" fn() -> *mut c_void>,
    pub destroy: Option<extern "C" fn(instance: *mut c_void) -> i32>,
    /// Writes one batch frame.
    pub on_enable: Option<ArrowEnableFn>,
    pub on_disable: Option<extern "C" fn(instance: *mut c_void) -> i32>,
    /// Reads one event frame and writes one event reply frame.
    pub on_event: Option<ArrowEventFn>,
    /// Writes the state as raw bytes.
    pub export_state: Option<ArrowExportFn>,
    /// Reads exported state. With [`ARROW_ERR_REFUSED`] it has written the reason.
    pub import_state: Option<
        extern "C" fn(
            instance: *mut c_void,
            state: ArrowSlice,
            write_cb: ArrowWriteFn,
            write_ctx: *mut c_void,
        ) -> i32,
    >,
    /// Writes the plugin id as UTF-8.
    pub id: Option<ArrowExportFn>,
}

pub type ArrowEnableFn = extern "C" fn(
    instance: *mut c_void,
    query: ArrowHostQueryFn,
    query_ctx: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32;

pub type ArrowEventFn = extern "C" fn(
    instance: *mut c_void,
    event: ArrowSlice,
    query: ArrowHostQueryFn,
    query_ctx: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32;

pub type ArrowExportFn =
    extern "C" fn(instance: *mut c_void, write_cb: ArrowWriteFn, write_ctx: *mut c_void) -> i32;

/// Writes validated priority, phase and boolean bytes to distinct caller-owned outputs.
pub type ArrowEventPolicyFn = extern "C" fn(
    instance: *mut c_void,
    opcode: u16,
    out_priority: *mut u8,
    out_phase: *mut u8,
    out_ignore_cancelled: *mut u8,
) -> i32;

/// Reserves exactly one bounded, writable batch frame buffer in the host allocator.
/// The allocation remains host-owned on every success or error path. The plugin must
/// neither free it nor retain it beyond the callback, and must return its exact pointer/length.
pub type ArrowReserveBatchFn = extern "C" fn(host_ctx: *mut c_void, len: usize) -> *mut u8;

/// The versioned host interface supplied only to the optional state-aware event callback.
/// Both operations are synchronous and valid only during that callback. Query answers
/// come from an immutable snapshot; reservation does not mutate game state.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ArrowHostVTable {
    pub struct_size: usize,
    pub abi_major: u16,
    pub abi_minor: u16,
    pub query: Option<ArrowHostQueryFn>,
    pub reserve_batch: Option<ArrowReserveBatchFn>,
}

/// Input is the existing event frame and three strict state bytes. On success the action
/// is 0 (Continue) or 1 (Cancel), and the batch pointer/length identify the host reservation.
/// On error no returned action or batch may be used.
pub type ArrowEventWithStateFn = extern "C" fn(
    instance: *mut c_void,
    host: *const ArrowHostVTable,
    host_ctx: *mut c_void,
    event_ptr: *const u8,
    event_len: usize,
    cancelled: u8,
    phase: u8,
    priority: u8,
    out_action: *mut u8,
    out_batch_ptr: *mut *mut u8,
    out_batch_len: *mut usize,
) -> i32;

/// The legacy type above is the fixed, public ABI prefix. Keeping it separately sized
/// preserves old Rust source and the locked layout contract. New exports advertise this
/// allocation's total size in the prefix; loaders may read only fully present tail fields.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ArrowPluginVTableExtended {
    pub legacy: ArrowPluginVTable,
    pub event_policy: Option<ArrowEventPolicyFn>,
    pub on_event_with_state: Option<ArrowEventWithStateFn>,
}

const _: () = {
    assert!(std::mem::offset_of!(ArrowPluginVTableExtended, legacy) == 0);
    assert!(
        std::mem::offset_of!(ArrowPluginVTableExtended, event_policy)
            == size_of::<ArrowPluginVTable>()
    );
    assert!(
        std::mem::offset_of!(ArrowPluginVTableExtended, on_event_with_state)
            == size_of::<ArrowPluginVTable>() + size_of::<Option<ArrowEventPolicyFn>>()
    );
    assert!(
        std::mem::align_of::<ArrowPluginVTableExtended>()
            == std::mem::align_of::<ArrowPluginVTable>()
    );
};

impl ArrowPluginVTableExtended {
    /// Full allocation for a newly exported plugin. The frame ABI minor is unchanged;
    /// the optional extension is negotiated solely by prefix size and non-null tail entries.
    #[must_use]
    pub const fn of<P: PluginEntry + Default + 'static>() -> Self {
        let mut legacy = ArrowPluginVTable::of::<P>();
        legacy.struct_size = size_of::<Self>();
        Self {
            legacy,
            event_policy: Some(event_policy::<P>),
            on_event_with_state: Some(on_event_with_state::<P>),
        }
    }
}

/// Strict byte-to-enum mapping shared by both sides of the event extension.
#[must_use]
pub fn decode_event_priority(raw: u8) -> Option<EventPriority> {
    const VALUES: [EventPriority; 6] = [
        EventPriority::Lowest,
        EventPriority::Low,
        EventPriority::Normal,
        EventPriority::High,
        EventPriority::Highest,
        EventPriority::Monitor,
    ];
    VALUES.get(usize::from(raw)).copied()
}

#[must_use]
pub fn decode_event_phase(raw: u8) -> Option<EventPhase> {
    const VALUES: [EventPhase; 3] = [
        EventPhase::PreCommit,
        EventPhase::PostCommit,
        EventPhase::Monitor,
    ];
    VALUES.get(usize::from(raw)).copied()
}

impl ArrowPluginVTable {
    /// The vtable of `P`, for [`export_native_plugin!`](crate::export_native_plugin).
    #[must_use]
    pub const fn of<P: PluginEntry + Default + 'static>() -> Self {
        Self {
            struct_size: size_of::<Self>(),
            abi_major: ABI_MAJOR,
            abi_minor: ABI_MINOR,
            schema_hash: SCHEMA_HASH,
            create: Some(create::<P>),
            destroy: Some(destroy::<P>),
            on_enable: Some(on_enable::<P>),
            on_disable: Some(on_disable::<P>),
            on_event: Some(on_event::<P>),
            export_state: Some(export_state::<P>),
            import_state: Some(import_state::<P>),
            id: Some(id::<P>),
        }
    }
}

/// Exports a [`PluginEntry`] type that implements [`Default`] as a native plugin.
///
/// Use it once, in a crate with `crate-type = ["cdylib"]`.
#[macro_export]
macro_rules! export_native_plugin {
    ($plugin:ty) => {
        const _: () = assert!(
            cfg!(panic = "unwind"),
            "an Arrow plugin must be built with panic = \"unwind\""
        );

        #[unsafe(no_mangle)]
        pub extern "C" fn arrow_plugin_vtable() -> *const $crate::c_abi::ArrowPluginVTable {
            static VTABLE: $crate::c_abi::ArrowPluginVTableExtended =
                $crate::c_abi::ArrowPluginVTableExtended::of::<$plugin>();
            (&raw const VTABLE).cast::<$crate::c_abi::ArrowPluginVTable>()
        }
    };
}

/// Collects what the other side writes, up to one maximal frame.
#[derive(Debug, Default)]
pub struct WriteSink(Vec<u8>);

impl WriteSink {
    /// Calls `f` with a write callback that appends to a new sink, and returns the result and output.
    pub fn collect<R>(f: impl FnOnce(ArrowWriteFn, *mut c_void) -> R) -> (R, Vec<u8>) {
        extern "C" fn append(ctx: *mut c_void, ptr: *const u8, len: usize) -> i32 {
            // Reject malformed lengths/ranges before constructing any reference.
            let sink_ptr = ctx.cast::<WriteSink>();
            if !valid_typed_ptr(sink_ptr)
                || len > MAX_OUTPUT
                || !ranges_disjoint(sink_ptr.addr(), size_of::<WriteSink>(), ptr.addr(), len)
            {
                return ARROW_ERR_INVALID;
            }
            // SAFETY: the caller of this callback supplies the live sink
            // from collect, and a valid non-overlapping readable input.
            let sink = unsafe { &mut *sink_ptr };
            if sink
                .0
                .len()
                .checked_add(len)
                .is_none_or(|total| total > MAX_OUTPUT)
                || !ranges_disjoint(sink.0.as_ptr().addr(), sink.0.capacity(), ptr.addr(), len)
            {
                return ARROW_ERR_INVALID;
            }
            let Some(bytes) = (unsafe { ArrowSlice { ptr, len }.bytes() }) else {
                return ARROW_ERR_INVALID;
            };
            sink.0.extend_from_slice(bytes);
            ARROW_OK
        }
        let mut sink = Self::default();
        let result = f(append, (&raw mut sink).cast());
        (result, sink.0)
    }
}

/// Runs `f`, turning a panic into [`ARROW_ERR_PANIC`].
pub fn guard(f: impl FnOnce() -> i32) -> i32 {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(payload) => {
            // Dropping a payload can panic again, outside of the catch.
            std::mem::forget(payload);
            ARROW_ERR_PANIC
        }
    }
}

// ---- plugin side -------------------------------------------------------------------------------

/// The host, seen from inside a plugin.
struct RemoteHost<'a> {
    query: ArrowHostQueryFn,
    ctx: *mut c_void,
    call: PhantomData<&'a ()>,
}

impl HostQueryPort for RemoteHost<'_> {
    fn query(&self, query: &HostQuery) -> Result<HostReply, ContextFault> {
        const REQUEST: u32 = 1;
        let frame = codec::encode_query(query, REQUEST).map_err(ContextFault::Encode)?;
        let (code, reply) = WriteSink::collect(|write, write_ctx| {
            (self.query)(
                self.ctx,
                ArrowSlice::new(frame.as_bytes()),
                write,
                write_ctx,
            )
        });
        if code != ARROW_OK {
            return Err(ContextFault::Query(code));
        }
        codec::decode_reply(&reply, query.opcode(), REQUEST)
            .map_err(|_| ContextFault::Query(ARROW_ERR_CODEC))
    }
}

/// Runs `f` on the instance behind `ptr`.
fn with<P>(ptr: *mut c_void, f: impl FnOnce(&mut P) -> i32) -> i32 {
    if !valid_typed_ptr(ptr.cast::<P>()) {
        return ARROW_ERR_INVALID;
    }
    guard(|| {
        // SAFETY: `ptr` came from `create::<P>`, and the host calls one function at a time.
        unsafe { ptr.cast::<P>().as_mut() }.map_or(ARROW_ERR_INVALID, f)
    })
}

fn write(bytes: &[u8], write_cb: ArrowWriteFn, write_ctx: *mut c_void) -> i32 {
    if bytes.len() > MAX_OUTPUT {
        return ARROW_ERR_INVALID;
    }
    write_cb(write_ctx, bytes.as_ptr(), bytes.len())
}

/// Runs a callback and writes the frame `encode` makes of it.
fn callback<R>(
    host: &RemoteHost<'_>,
    run: impl FnOnce(&mut PluginContext<'_>) -> R,
    encode: impl FnOnce(R, codec::HostCommandBatch) -> Result<FrameBuffer, codec::EncodeError>,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    let mut ctx = PluginContext::new(host);
    let result = run(&mut ctx);
    match ctx.finish() {
        Ok(batch) => encode(result, batch).map_or(ARROW_ERR_CODEC, |f| {
            write(f.as_bytes(), write_cb, write_ctx)
        }),
        Err(ContextFault::Query(_)) => ARROW_ERR_HOST,
        Err(ContextFault::Encode(_)) => ARROW_ERR_CODEC,
    }
}

extern "C" fn create<P: PluginEntry + Default>() -> *mut c_void {
    let mut instance = ptr::null_mut();
    let code = guard(|| {
        instance = Box::into_raw(Box::new(P::default())).cast();
        ARROW_OK
    });
    if code == ARROW_OK {
        instance
    } else {
        ptr::null_mut()
    }
}

extern "C" fn destroy<P: PluginEntry>(instance: *mut c_void) -> i32 {
    guard(|| {
        if !valid_typed_ptr(instance.cast::<P>()) {
            return ARROW_ERR_INVALID;
        }
        // SAFETY: `instance` came from `create::<P>`, and the host never uses it again.
        let plugin = unsafe { Box::from_raw(instance.cast::<P>()) };
        drop(plugin);
        ARROW_OK
    })
}

extern "C" fn on_enable<P: PluginEntry>(
    instance: *mut c_void,
    query: ArrowHostQueryFn,
    query_ctx: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    with::<P>(instance, |plugin| {
        let host = RemoteHost {
            query,
            ctx: query_ctx,
            call: PhantomData,
        };
        callback(
            &host,
            |ctx| plugin.on_enable(ctx),
            |(), batch| codec::encode_batch(&batch),
            write_cb,
            write_ctx,
        )
    })
}

extern "C" fn on_disable<P: PluginEntry>(instance: *mut c_void) -> i32 {
    with::<P>(instance, |plugin| {
        plugin.on_disable();
        ARROW_OK
    })
}

extern "C" fn on_event<P: PluginEntry>(
    instance: *mut c_void,
    event: ArrowSlice,
    query: ArrowHostQueryFn,
    query_ctx: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    if event.len > MAX_OUTPUT
        || !ranges_disjoint(instance.addr(), size_of::<P>(), event.ptr.addr(), event.len)
    {
        return ARROW_ERR_INVALID;
    }
    with::<P>(instance, |plugin| {
        // SAFETY: the host keeps the event frame alive and unchanged during the call.
        let Some(frame) = (unsafe { event.bytes() }) else {
            return ARROW_ERR_INVALID;
        };
        let Ok(event) = codec::decode_event(frame) else {
            return ARROW_ERR_CODEC;
        };
        let host = RemoteHost {
            query,
            ctx: query_ctx,
            call: PhantomData,
        };
        callback(
            &host,
            |ctx| plugin.on_event(&event, ctx),
            |action, batch| {
                codec::encode_event_reply(&EventReply { action, batch }, event.opcode())
            },
            write_cb,
            write_ctx,
        )
    })
}

extern "C" fn event_policy<P: PluginEntry>(
    instance: *mut c_void,
    opcode: u16,
    out_priority: *mut u8,
    out_phase: *mut u8,
    out_ignore_cancelled: *mut u8,
) -> i32 {
    // The caller provides three distinct, writable bytes. Initialize all valid outputs before
    // entering user code; no policy returned on error is usable.
    if ![out_priority, out_phase, out_ignore_cancelled]
        .into_iter()
        .all(|out| {
            valid_typed_ptr(out) && ranges_disjoint(out.addr(), 1, instance.addr(), size_of::<P>())
        })
        || out_priority == out_phase
        || out_priority == out_ignore_cancelled
        || out_phase == out_ignore_cancelled
    {
        return ARROW_ERR_INVALID;
    }
    // SAFETY: the extension caller supplies writable output bytes for this callback.
    unsafe {
        out_priority.write(0);
        out_phase.write(0);
        out_ignore_cancelled.write(0);
    }
    if !valid_typed_ptr(instance.cast::<P>()) {
        return ARROW_ERR_INVALID;
    }
    with::<P>(instance, |plugin| {
        let policy = plugin.event_policy(opcode).normalized();
        // SAFETY: validated non-null distinct outputs, still borrowed by the caller.
        unsafe {
            out_priority.write(policy.priority as u8);
            out_phase.write(policy.phase as u8);
            out_ignore_cancelled.write(u8::from(policy.ignore_cancelled));
        }
        ARROW_OK
    })
}

/// Validates the versioned host interface before reading its known layout.
/// SAFETY: the host owns the allocation and makes its declared bytes readable for this call.
unsafe fn read_event_host(host: *const ArrowHostVTable) -> Option<ArrowHostVTable> {
    if !valid_typed_ptr(host) {
        return None;
    }
    // SAFETY: a valid host table begins with one readable size word.
    let size = unsafe { host.cast::<usize>().read() };
    if size < size_of::<ArrowHostVTable>() || size > isize::MAX as usize {
        return None;
    }
    // SAFETY: the host declares enough bytes for this version's known fields.
    let table = unsafe { host.read() };
    if table.abi_major != HOST_EVENT_ABI_MAJOR
        || table.abi_minor > HOST_EVENT_ABI_MINOR
        || table.query.is_none()
        || table.reserve_batch.is_none()
    {
        return None;
    }
    Some(table)
}

/// Reject overlapping output regions before initializing them.
fn disjoint_event_outputs(action: *mut u8, batch: *mut *mut u8, len: *mut usize) -> bool {
    let (a, b, l) = (action.addr(), batch.addr(), len.addr());
    ranges_disjoint(a, size_of::<u8>(), b, size_of::<*mut u8>())
        && ranges_disjoint(a, size_of::<u8>(), l, size_of::<usize>())
        && ranges_disjoint(b, size_of::<*mut u8>(), l, size_of::<usize>())
}

extern "C" fn on_event_with_state<P: PluginEntry>(
    instance: *mut c_void,
    host: *const ArrowHostVTable,
    host_ctx: *mut c_void,
    event_ptr: *const u8,
    event_len: usize,
    cancelled: u8,
    phase: u8,
    priority: u8,
    out_action: *mut u8,
    out_batch_ptr: *mut *mut u8,
    out_batch_len: *mut usize,
) -> i32 {
    let outputs = [
        (out_action.addr(), size_of::<u8>()),
        (out_batch_ptr.addr(), size_of::<*mut u8>()),
        (out_batch_len.addr(), size_of::<usize>()),
    ];
    let inputs = [
        (instance.addr(), size_of::<P>()),
        (host.addr(), size_of::<ArrowHostVTable>()),
        (event_ptr.addr(), event_len),
    ];
    if !valid_typed_ptr(out_action)
        || !valid_typed_ptr(out_batch_ptr)
        || !valid_typed_ptr(out_batch_len)
        || !disjoint_event_outputs(out_action, out_batch_ptr, out_batch_len)
        || outputs
            .iter()
            .any(|&(a, n)| inputs.iter().any(|&(b, m)| !ranges_disjoint(a, n, b, m)))
    {
        return ARROW_ERR_INVALID;
    }
    // SAFETY: the host supplies distinct writable outputs; no allocation has been made.
    unsafe {
        out_action.write(0);
        out_batch_ptr.write(ptr::null_mut());
        out_batch_len.write(0);
    }
    if !valid_typed_ptr(instance.cast::<P>())
        || host_ctx.is_null()
        || event_ptr.is_null()
        || !(HEADER_LEN..=MAX_OUTPUT).contains(&event_len)
        || cancelled > 1
        || !ranges_disjoint(instance.addr(), size_of::<P>(), event_ptr.addr(), event_len)
        || !ranges_disjoint(
            instance.addr(),
            size_of::<P>(),
            host.addr(),
            size_of::<ArrowHostVTable>(),
        )
    {
        return ARROW_ERR_INVALID;
    }
    let (Some(phase), Some(priority)) =
        (decode_event_phase(phase), decode_event_priority(priority))
    else {
        return ARROW_ERR_INVALID;
    };
    if priority == EventPriority::Monitor && phase != EventPhase::Monitor {
        return ARROW_ERR_INVALID;
    }
    // Normal native SDK builds cannot construct the observation-only PluginContext.
    // Fail closed rather than let an observer read its own speculative mutation overlay.
    if phase == EventPhase::Monitor {
        return ARROW_ERR_REFUSED;
    }
    with::<P>(instance, |plugin| {
        // SAFETY: the host owns the interface and event allocation for this callback.
        let (Some(table), Some(frame)) = (unsafe {
            (
                read_event_host(host),
                ArrowSlice {
                    ptr: event_ptr,
                    len: event_len,
                }
                .bytes(),
            )
        }) else {
            return ARROW_ERR_INVALID;
        };
        let (Some(query), Some(reserve_batch)) = (table.query, table.reserve_batch) else {
            return ARROW_ERR_INVALID;
        };
        let Ok(event) = codec::decode_event(frame) else {
            return ARROW_ERR_CODEC;
        };
        let remote = RemoteHost {
            query,
            ctx: host_ctx,
            call: PhantomData,
        };
        let mut ctx = PluginContext::new(&remote);
        let state = EventContextState {
            cancelled: cancelled == 1,
            phase,
            priority,
        };
        let action = plugin.on_event_with_state(&event, state, &mut ctx);
        let batch = match ctx.finish() {
            Ok(batch) => batch,
            Err(ContextFault::Query(_)) => return ARROW_ERR_HOST,
            Err(ContextFault::Encode(_)) => return ARROW_ERR_CODEC,
        };
        let Ok(frame) = codec::encode_batch(&batch) else {
            return ARROW_ERR_CODEC;
        };
        let bytes = frame.as_bytes();
        let reserved = reserve_batch(host_ctx, bytes.len());
        if reserved.is_null()
            || range_end(reserved.addr(), bytes.len()).is_none()
            || !ranges_disjoint(
                reserved.addr(),
                bytes.len(),
                bytes.as_ptr().addr(),
                bytes.len(),
            )
            || outputs
                .iter()
                .chain(inputs.iter())
                .any(|&(a, n)| !ranges_disjoint(reserved.addr(), bytes.len(), a, n))
        {
            return ARROW_ERR_HOST;
        }
        let action = match action {
            EventAction::Continue => 0,
            EventAction::Cancel => 1,
        };
        // SAFETY: reserve_batch returned host-owned writable storage of precisely this length;
        // the frame is plugin-owned and does not overlap. The host owns and frees the reservation,
        // even if the call fails or panics after reserving it.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), reserved, bytes.len());
            out_action.write(action);
            out_batch_ptr.write(reserved);
            out_batch_len.write(bytes.len());
        }
        ARROW_OK
    })
}

extern "C" fn export_state<P: PluginEntry>(
    instance: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    with::<P>(instance, |plugin| {
        write(&plugin.export_state(), write_cb, write_ctx)
    })
}

extern "C" fn import_state<P: PluginEntry>(
    instance: *mut c_void,
    state: ArrowSlice,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    if state.len > MAX_OUTPUT
        || !ranges_disjoint(instance.addr(), size_of::<P>(), state.ptr.addr(), state.len)
    {
        return ARROW_ERR_INVALID;
    }
    with::<P>(instance, |plugin| {
        // SAFETY: the host keeps the state alive and unchanged during the call.
        let Some(state) = (unsafe { state.bytes() }) else {
            return ARROW_ERR_INVALID;
        };
        match plugin.import_state(state) {
            Ok(()) => ARROW_OK,
            Err(reason) => match write(reason.as_bytes(), write_cb, write_ctx) {
                ARROW_OK => ARROW_ERR_REFUSED,
                code => code,
            },
        }
    })
}

extern "C" fn id<P: PluginEntry>(
    instance: *mut c_void,
    write_cb: ArrowWriteFn,
    write_ctx: *mut c_void,
) -> i32 {
    with::<P>(instance, |plugin| {
        write(plugin.id().as_bytes(), write_cb, write_ctx)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatText, EventAction, HostEvent, Location, PlayerJoin, PlayerName, PlayerRef};

    #[derive(Default)]
    struct Fussy {
        calls: u32,
    }

    impl PluginEntry for Fussy {
        fn id(&self) -> &str {
            "fussy"
        }

        fn on_event(&mut self, event: &HostEvent, ctx: &mut PluginContext<'_>) -> EventAction {
            self.calls += 1;
            let HostEvent::PlayerJoin(join) = event else {
                return EventAction::Cancel;
            };
            ctx.send_message(
                join.player,
                ChatText::new(format!("call {}", self.calls)).unwrap(),
            );
            assert_ne!(join.name.as_str(), "boom", "asked to panic");
            if join.name.as_str() == "ask" {
                assert_eq!(ctx.get_player(join.player.uuid()), None);
            }
            EventAction::Continue
        }
    }

    extern "C" fn no_host(_: *mut c_void, _: ArrowSlice, _: ArrowWriteFn, _: *mut c_void) -> i32 {
        ARROW_ERR_INVALID
    }

    fn join(name: &str) -> HostEvent {
        HostEvent::PlayerJoin(PlayerJoin {
            player: PlayerRef::new([7; 16], 3),
            name: PlayerName::new(name).unwrap(),
            location: Location::new(0.0, 64.0, 0.0, 0.0, 0.0),
        })
    }

    fn send(
        vtable: &ArrowPluginVTable,
        instance: *mut c_void,
        event: &HostEvent,
    ) -> (i32, Vec<u8>) {
        let frame = codec::encode_event(event).unwrap();
        WriteSink::collect(|write, ctx| {
            vtable.on_event.unwrap()(
                instance,
                ArrowSlice::new(frame.as_bytes()),
                no_host,
                ptr::null_mut(),
                write,
                ctx,
            )
        })
    }

    #[test]
    fn a_panicking_callback_returns_a_code_without_output_and_the_plugin_lives_on() {
        let vtable = ArrowPluginVTable::of::<Fussy>();
        let instance = vtable.create.unwrap()();
        assert_eq!(
            send(&vtable, instance, &join("boom")),
            (ARROW_ERR_PANIC, Vec::new())
        );
        let (code, frame) = send(&vtable, instance, &join("calm"));
        assert_eq!(code, ARROW_OK);
        let reply = codec::decode_event_reply(&frame, join("calm").opcode()).unwrap();
        assert_eq!(reply.action, EventAction::Continue);
        let expected = crate::SendMessage {
            player: PlayerRef::new([7; 16], 3),
            text: ChatText::new("call 2").unwrap(),
        };
        assert_eq!(
            reply.batch.commands(),
            [crate::HostCommand::SendMessage(expected)]
        );
        assert_eq!(vtable.destroy.unwrap()(instance), ARROW_OK);
    }

    #[test]
    fn a_failed_host_query_discards_the_callback() {
        let vtable = ArrowPluginVTable::of::<Fussy>();
        let instance = vtable.create.unwrap()();
        assert_eq!(
            send(&vtable, instance, &join("ask")),
            (ARROW_ERR_HOST, Vec::new())
        );
        assert_eq!(vtable.destroy.unwrap()(instance), ARROW_OK);
    }

    #[test]
    fn unexpected_state_is_refused_with_a_reason_and_null_is_invalid() {
        let vtable = ArrowPluginVTable::of::<Fussy>();
        let instance = vtable.create.unwrap()();
        let (code, reason) = WriteSink::collect(|write, ctx| {
            vtable.import_state.unwrap()(instance, ArrowSlice::new(b"old"), write, ctx)
        });
        assert_eq!(code, ARROW_ERR_REFUSED);
        assert_eq!(
            String::from_utf8(reason).unwrap(),
            "`fussy` does not import state, but 3 bytes were saved"
        );
        assert_eq!(vtable.destroy.unwrap()(instance), ARROW_OK);
        assert_eq!(vtable.destroy.unwrap()(ptr::null_mut()), ARROW_ERR_INVALID);
        assert_eq!(
            vtable.on_disable.unwrap()(ptr::null_mut()),
            ARROW_ERR_INVALID
        );
    }

    #[test]
    fn layout_is_fixed() {
        use std::mem::offset_of;
        let word = size_of::<usize>();
        assert_eq!(offset_of!(ArrowPluginVTable, struct_size), 0);
        assert_eq!(offset_of!(ArrowPluginVTable, abi_major), word);
        assert_eq!(offset_of!(ArrowPluginVTable, abi_minor), word + 2);
        assert_eq!(offset_of!(ArrowPluginVTable, schema_hash), word + 4);
        assert_eq!(offset_of!(ArrowPluginVTable, create), word + 8);
        assert_eq!(size_of::<ArrowPluginVTable>(), word + 8 + 8 * word);
        assert_eq!(
            size_of::<ArrowPluginVTableExtended>(),
            size_of::<ArrowPluginVTable>() + 2 * word
        );
    }

    #[derive(Default)]
    struct Stateful {
        calls: u32,
        last_state: Option<EventContextState>,
        last_seen_location: Option<Location>,
    }

    const PLAYER_UUID: [u8; 16] = [9; 16];
    const START_LOC: Location = Location::new(1.0, 64.0, 2.0, 0.0, 0.0);
    const TARGET_LOC: Location = Location::new(100.5, 72.0, -50.25, 90.0, -15.0);

    impl PluginEntry for Stateful {
        fn id(&self) -> &str {
            "stateful"
        }

        fn on_event(&mut self, _: &HostEvent, _: &mut PluginContext<'_>) -> EventAction {
            panic!("extended vtable should call on_event_with_state");
        }

        fn event_policy(&self, event_opcode: u16) -> crate::EventDispatchPolicy {
            if event_opcode == crate::abi::opcode::PLAYER_JOIN {
                // Intentionally ask for PreCommit with Monitor priority to test normalization.
                return crate::EventDispatchPolicy {
                    priority: EventPriority::Monitor,
                    phase: EventPhase::PreCommit,
                    ignore_cancelled: true,
                };
            }
            assert_ne!(event_opcode, 0xFFFF, "policy panic");
            crate::EventDispatchPolicy {
                priority: EventPriority::High,
                phase: EventPhase::PreCommit,
                ignore_cancelled: true,
            }
        }

        fn on_event_with_state(
            &mut self,
            event: &HostEvent,
            state: EventContextState,
            ctx: &mut PluginContext<'_>,
        ) -> EventAction {
            self.calls += 1;
            self.last_state = Some(state);
            let HostEvent::PlayerChat(chat) = event else {
                return EventAction::Continue;
            };
            assert_ne!(chat.message.as_str(), "boom", "state callback panic");
            let found = ctx
                .get_player(chat.player.uuid())
                .expect("host answers GetPlayer");
            assert_eq!(found.location, START_LOC);
            ctx.teleport(found.player, TARGET_LOC)
                .expect("finite location");
            ctx.send_message(
                found.player,
                ChatText::new(format!("call {}", self.calls)).unwrap(),
            );
            self.last_seen_location = Some(
                ctx.get_player(chat.player.uuid())
                    .expect("overlay")
                    .location,
            );
            if chat.message.as_str() == "cancel" {
                EventAction::Cancel
            } else {
                EventAction::Continue
            }
        }
    }

    struct TestHostCtx {
        reserve_calls: usize,
        fail_reserve: bool,
        reservation: Option<Vec<u8>>,
    }

    extern "C" fn test_host_query(
        _: *mut c_void,
        req: ArrowSlice,
        write_cb: ArrowWriteFn,
        write_ctx: *mut c_void,
    ) -> i32 {
        // SAFETY: test caller passes a readable encoded query slice.
        let Some(bytes) = (unsafe { req.bytes() }) else {
            return ARROW_ERR_INVALID;
        };
        let Ok((req_id, HostQuery::GetPlayer(get))) = codec::decode_query(bytes) else {
            return ARROW_ERR_CODEC;
        };
        let reply = if get.uuid == PLAYER_UUID {
            HostReply::GetPlayer(Some(crate::abi::GetPlayerReply {
                player: PlayerRef::new(PLAYER_UUID, 5),
                name: PlayerName::new("Alex").unwrap(),
                location: START_LOC,
                on_ground: true,
                messages_delivered: 0,
            }))
        } else {
            HostReply::GetPlayer(None)
        };
        let frame = codec::encode_reply(&reply, req_id).unwrap();
        write_cb(write_ctx, frame.as_bytes().as_ptr(), frame.as_bytes().len())
    }

    extern "C" fn test_reserve_batch(host_ctx: *mut c_void, len: usize) -> *mut u8 {
        // SAFETY: test passes a live `&mut TestHostCtx`.
        let host = unsafe { &mut *host_ctx.cast::<TestHostCtx>() };
        host.reserve_calls += 1;
        if host.fail_reserve
            || host.reservation.is_some()
            || !(HEADER_LEN..=MAX_OUTPUT).contains(&len)
        {
            return ptr::null_mut();
        }
        let mut buf = vec![0u8; len];
        let ptr = buf.as_mut_ptr();
        host.reservation = Some(buf);
        ptr
    }

    fn chat(message: &str) -> HostEvent {
        HostEvent::PlayerChat(crate::PlayerChat {
            player: PlayerRef::new(PLAYER_UUID, 5),
            name: PlayerName::new("Alex").unwrap(),
            message: ChatText::new(message).unwrap(),
        })
    }

    #[test]
    fn extended_vtable_event_policy_and_on_event_with_state_roundtrip() {
        let ext = ArrowPluginVTableExtended::of::<Stateful>();
        assert_eq!(
            ext.legacy.struct_size,
            size_of::<ArrowPluginVTableExtended>()
        );
        let instance = ext.legacy.create.unwrap()();
        let policy_fn = ext.event_policy.unwrap();
        let state_fn = ext.on_event_with_state.unwrap();

        // event_policy normalizes Monitor priority -> Monitor phase and preserves High/PreCommit.
        let (mut prio, mut phase, mut ign) = (u8::MAX, u8::MAX, u8::MAX);
        assert_eq!(
            policy_fn(
                instance,
                crate::abi::opcode::PLAYER_JOIN,
                &mut prio,
                &mut phase,
                &mut ign
            ),
            ARROW_OK
        );
        assert_eq!(
            (prio, phase, ign),
            (EventPriority::Monitor as u8, EventPhase::Monitor as u8, 1)
        );

        assert_eq!(
            policy_fn(
                instance,
                crate::abi::opcode::PLAYER_CHAT,
                &mut prio,
                &mut phase,
                &mut ign
            ),
            ARROW_OK
        );
        assert_eq!(
            (prio, phase, ign),
            (EventPriority::High as u8, EventPhase::PreCommit as u8, 1)
        );

        // Panicking event_policy is caught and returns ARROW_ERR_PANIC with zeroed outputs.
        (prio, phase, ign) = (9, 9, 9);
        assert_eq!(
            policy_fn(instance, 0xFFFF, &mut prio, &mut phase, &mut ign),
            ARROW_ERR_PANIC
        );
        assert_eq!((prio, phase, ign), (0, 0, 0));

        // Aliased / null output pointers are rejected before touching plugin state.
        assert_eq!(
            policy_fn(
                instance,
                crate::abi::opcode::PLAYER_CHAT,
                &mut prio,
                &mut prio,
                &mut ign
            ),
            ARROW_ERR_INVALID
        );
        assert_eq!(
            policy_fn(
                instance,
                crate::abi::opcode::PLAYER_CHAT,
                ptr::null_mut(),
                &mut phase,
                &mut ign
            ),
            ARROW_ERR_INVALID
        );

        // Full state-aware roundtrip with HostQuery + pending teleport overlay + reserve_batch.
        let host_vtable = ArrowHostVTable {
            struct_size: size_of::<ArrowHostVTable>(),
            abi_major: HOST_EVENT_ABI_MAJOR,
            abi_minor: HOST_EVENT_ABI_MINOR,
            query: Some(test_host_query),
            reserve_batch: Some(test_reserve_batch),
        };
        let frame = codec::encode_event(&chat("cancel")).unwrap();
        let mut host_ctx = TestHostCtx {
            reserve_calls: 0,
            fail_reserve: false,
            reservation: None,
        };
        let (mut out_action, mut out_ptr, mut out_len) = (99u8, ptr::dangling_mut(), 999usize);
        let code = state_fn(
            instance,
            &host_vtable,
            (&raw mut host_ctx).cast(),
            frame.as_bytes().as_ptr(),
            frame.as_bytes().len(),
            1,
            EventPhase::PreCommit as u8,
            EventPriority::High as u8,
            &mut out_action,
            &mut out_ptr,
            &mut out_len,
        );
        assert_eq!(code, ARROW_OK);
        assert_eq!(out_action, 1);
        assert_eq!(host_ctx.reserve_calls, 1);
        let reserved = host_ctx.reservation.as_ref().unwrap();
        assert_eq!(out_ptr, reserved.as_ptr().cast_mut());
        assert_eq!(out_len, reserved.len());
        let batch = codec::decode_batch(reserved).unwrap();
        assert_eq!(
            batch.commands(),
            [
                crate::HostCommand::Teleport(crate::Teleport {
                    player: PlayerRef::new(PLAYER_UUID, 5),
                    to: TARGET_LOC,
                }),
                crate::HostCommand::SendMessage(crate::SendMessage {
                    player: PlayerRef::new(PLAYER_UUID, 5),
                    text: ChatText::new("call 1").unwrap(),
                }),
            ]
        );
        // SAFETY: `instance` is our live `Stateful` created above.
        let state_ref = unsafe { &*instance.cast::<Stateful>() };
        assert_eq!(
            state_ref.last_state,
            Some(EventContextState {
                cancelled: true,
                phase: EventPhase::PreCommit,
                priority: EventPriority::High
            })
        );
        assert_eq!(state_ref.last_seen_location, Some(TARGET_LOC));

        // Panic inside on_event_with_state returns ARROW_ERR_PANIC, never reserves, and plugin survives.
        let boom = codec::encode_event(&chat("boom")).unwrap();
        let mut host_ctx = TestHostCtx {
            reserve_calls: 0,
            fail_reserve: false,
            reservation: None,
        };
        (out_action, out_ptr, out_len) = (7, ptr::dangling_mut(), 123);
        let code = state_fn(
            instance,
            &host_vtable,
            (&raw mut host_ctx).cast(),
            boom.as_bytes().as_ptr(),
            boom.as_bytes().len(),
            0,
            EventPhase::PreCommit as u8,
            EventPriority::Normal as u8,
            &mut out_action,
            &mut out_ptr,
            &mut out_len,
        );
        assert_eq!(code, ARROW_ERR_PANIC);
        assert_eq!(
            (
                out_action,
                out_ptr.is_null(),
                out_len,
                host_ctx.reserve_calls
            ),
            (0, true, 0, 0)
        );

        // reserve_batch returning null fails closed with ARROW_ERR_HOST and zeroed outputs.
        let ok_frame = codec::encode_event(&chat("hi")).unwrap();
        let mut host_ctx = TestHostCtx {
            reserve_calls: 0,
            fail_reserve: true,
            reservation: None,
        };
        let code = state_fn(
            instance,
            &host_vtable,
            (&raw mut host_ctx).cast(),
            ok_frame.as_bytes().as_ptr(),
            ok_frame.as_bytes().len(),
            0,
            EventPhase::PostCommit as u8,
            EventPriority::Low as u8,
            &mut out_action,
            &mut out_ptr,
            &mut out_len,
        );
        assert_eq!(code, ARROW_ERR_HOST);
        assert_eq!(
            (
                out_action,
                out_ptr.is_null(),
                out_len,
                host_ctx.reserve_calls
            ),
            (0, true, 0, 1)
        );
        assert_eq!(ext.legacy.destroy.unwrap()(instance), ARROW_OK);
    }

    #[test]
    fn extended_vtable_refuses_monitor_and_rejects_unnormalized_priority() {
        let ext = ArrowPluginVTableExtended::of::<Stateful>();
        let instance = ext.legacy.create.unwrap()();
        let state_fn = ext.on_event_with_state.unwrap();
        let host_vtable = ArrowHostVTable {
            struct_size: size_of::<ArrowHostVTable>(),
            abi_major: HOST_EVENT_ABI_MAJOR,
            abi_minor: HOST_EVENT_ABI_MINOR,
            query: Some(test_host_query),
            reserve_batch: Some(test_reserve_batch),
        };
        let frame = codec::encode_event(&chat("observe")).unwrap();
        let mut host_ctx = TestHostCtx {
            reserve_calls: 0,
            fail_reserve: false,
            reservation: None,
        };
        let (mut out_action, mut out_ptr, mut out_len) = (5u8, ptr::dangling_mut(), 77usize);

        // Monitor phase fails closed with ARROW_ERR_REFUSED before invoking plugin or reserve_batch.
        let code = state_fn(
            instance,
            &host_vtable,
            (&raw mut host_ctx).cast(),
            frame.as_bytes().as_ptr(),
            frame.as_bytes().len(),
            0,
            EventPhase::Monitor as u8,
            EventPriority::Monitor as u8,
            &mut out_action,
            &mut out_ptr,
            &mut out_len,
        );
        assert_eq!(code, ARROW_ERR_REFUSED);
        assert_eq!(
            (
                out_action,
                out_ptr.is_null(),
                out_len,
                host_ctx.reserve_calls
            ),
            (0, true, 0, 0)
        );

        // Priority::Monitor paired with PreCommit is rejected as invalid.
        let code = state_fn(
            instance,
            &host_vtable,
            (&raw mut host_ctx).cast(),
            frame.as_bytes().as_ptr(),
            frame.as_bytes().len(),
            0,
            EventPhase::PreCommit as u8,
            EventPriority::Monitor as u8,
            &mut out_action,
            &mut out_ptr,
            &mut out_len,
        );
        assert_eq!(code, ARROW_ERR_INVALID);
        assert_eq!(host_ctx.reserve_calls, 0);

        // SAFETY: `instance` is our live `Stateful`; verify neither rejected call invoked it.
        let state_ref = unsafe { &*instance.cast::<Stateful>() };
        assert_eq!(state_ref.calls, 0);
        assert_eq!(ext.legacy.destroy.unwrap()(instance), ARROW_OK);
    }

    #[test]
    fn event_enum_decoders_reject_every_out_of_range_raw_byte() {
        assert_eq!(decode_event_priority(5), Some(EventPriority::Monitor));
        for raw in 6..=u8::MAX {
            assert_eq!(
                decode_event_priority(raw),
                None,
                "invalid event priority {raw}"
            );
        }
        assert_eq!(decode_event_phase(2), Some(EventPhase::Monitor));
        for raw in 3..=u8::MAX {
            assert_eq!(decode_event_phase(raw), None, "invalid event phase {raw}");
        }
    }
}
