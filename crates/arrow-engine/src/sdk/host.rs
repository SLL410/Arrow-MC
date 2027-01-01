use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Read;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

use arrow_sdk::abi::{ABI_MAJOR, ABI_MINOR, EventReply, SCHEMA_HASH, codec};
use arrow_sdk::c_abi::{
    self, ARROW_ERR_CODEC, ARROW_ERR_INVALID, ARROW_OK, ArrowHostVTable, ArrowPluginVTable,
    ArrowPluginVTableExtended, ArrowSlice, ArrowWriteFn, WriteSink,
};
use arrow_sdk::{
    ContextFault, EventAction, EventContextState, EventDispatchPolicy, EventPhase,
    HostCommandBatch, HostEvent, HostQueryPort, PluginContext, PluginEntry,
};
use libloading::Library;
use sha2::{Digest, Sha256};

use super::events::{CallbackFault, EventSubscriptions, PluginCommands, SdkDispatch, Selection};
use super::snapshot::{SdkSnapshot, SnapshotError, SnapshotMetrics, SnapshotSource};

#[derive(Debug, thiserror::Error)]
pub enum SdkHostError {
    #[error("invalid plugin id {0:?}")]
    InvalidPluginId(String),
    #[error("plugin id already registered: {0}")]
    DuplicatePlugin(String),
    #[error("plugin callback failed: {0}")]
    Plugin(String),
    #[error("native plugin load failed: {0}")]
    NativeLoad(String),
    #[error("unsupported N2 event opcode {0}")]
    UnsupportedEvent(u16),
    #[error("invalid event: {0}")]
    InvalidEvent(String),
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// Explicit operator-approved native startup manifest. The digest identifies
/// trusted code; it is not a sandbox or proof of arbitrary C ABI safety.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedNativePlugin {
    pub absolute_path: PathBuf,
    pub expected_sha256: String,
    #[serde(default)]
    pub subscriptions: EventSubscriptions,
}

#[derive(Debug)]
pub struct PluginShutdown {
    pub plugin_id: String,
    pub state: Result<Vec<u8>, String>,
    pub disable: Result<(), String>,
}

/// Internal callback failures remain typed until the existing public
/// diagnostic boundaries. Transparent wrappers retain the SDK's exact Display.
#[derive(Debug, thiserror::Error)]
enum CallbackError {
    #[error("plugin callback panicked")]
    Panicked,
    #[error(transparent)]
    Context(ContextFault),
    #[error(transparent)]
    Encode(codec::EncodeError),
    #[error(transparent)]
    Decode(codec::DecodeError),
    #[error(transparent)]
    Utf8(std::string::FromUtf8Error),
    #[error("missing {0}")]
    MissingCallback(&'static str),
    #[error("invalid native {0}")]
    InvalidNativeValue(&'static str),
    #[error("native {0} ignored a host boundary fault")]
    HostBoundaryFault(&'static str),
    #[error("native callback did not reserve a batch")]
    MissingReservation,
    #[error("native callback returned a foreign batch pointer or length")]
    ForeignReservation,
    #[error("native SDK callback returned error {0}")]
    Status(i32),
}

struct PluginSlot {
    id: String,
    subscriptions: EventSubscriptions,
    plugin: PluginHandle,
}

enum PluginHandle {
    Static(Box<dyn PluginEntry>),
    Native(Box<NativePlugin>),
}

/// On every dispatch exit (including unwind), release the sole owned snapshot.
struct ActiveSnapshotGuard<'a> {
    slot: &'a mut Option<SdkSnapshot>,
}

impl Drop for ActiveSnapshotGuard<'_> {
    fn drop(&mut self) {
        drop(self.slot.take());
    }
}

/// Tick-thread-owned plugin instances. No game-state lock, I/O during event
/// capture, nor persistent shadow of player/world data belongs here.
pub struct SdkHost {
    plugins: Vec<PluginSlot>,
    snapshot_capacity: usize,
    metrics: SnapshotMetrics,
    active_snapshot: Option<SdkSnapshot>,
}

impl SdkHost {
    pub fn new(snapshot_capacity: usize) -> Self {
        Self {
            plugins: Vec::new(),
            snapshot_capacity,
            metrics: SnapshotMetrics::default(),
            active_snapshot: None,
        }
    }

    pub fn snapshot_metrics(&self) -> SnapshotMetrics {
        self.metrics
    }

    /// Number of owned synchronous dispatch snapshots (zero or one).
    pub fn pending_snapshots(&self) -> usize {
        usize::from(self.active_snapshot.is_some())
    }

    /// Logical retained row payload; excludes allocator overhead and borrowed
    /// startup views. Zero when no dispatch snapshot is held.
    pub fn retained_snapshot_bytes(&self) -> usize {
        self.active_snapshot
            .as_ref()
            .map_or(0, SdkSnapshot::retained_payload_bytes)
    }

    /// Register and enable a real static plugin before accepting connections.
    /// Commands from startup are returned to the owner, never executed here.
    pub fn register_static(
        &mut self,
        entry: Box<dyn PluginEntry>,
        subscriptions: EventSubscriptions,
        enable_snapshot: &SdkSnapshot,
    ) -> Result<HostCommandBatch, SdkHostError> {
        let id = catch_plugin(|| entry.id().to_owned())
            .map_err(|error| SdkHostError::Plugin(error.to_string()))?;
        self.register(
            id,
            PluginHandle::Static(entry),
            subscriptions,
            enable_snapshot,
        )
    }

    /// Administrative startup boundary for explicitly approved trusted native
    /// libraries. No discovery scan, fallback path or automatic loading.
    /// The operator must approve the exact absolute path and digest and keep
    /// the canonical file in an operator-controlled immutable location for the
    /// entire load; a digest does not make untrusted in-process code safe.
    pub fn load_approved_native(
        &mut self,
        spec: &TrustedNativePlugin,
        enable_snapshot: &SdkSnapshot,
    ) -> Result<HostCommandBatch, SdkHostError> {
        if !spec.absolute_path.is_absolute()
            || spec.expected_sha256.len() != 64
            || !spec
                .expected_sha256
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(SdkHostError::NativeLoad(
                "approved absolute path and SHA-256 required".into(),
            ));
        }
        let canonical = fs::canonicalize(&spec.absolute_path).map_err(native_io_error)?;
        if !canonical.is_absolute() || !fs::metadata(&canonical).map_err(native_io_error)?.is_file()
        {
            return Err(SdkHostError::NativeLoad(
                "approved plugin path is not a canonical regular file".into(),
            ));
        }
        // R2 boundary: startup-only file identity verification. Event capture
        // and callbacks never use this path or read from disk.
        let mut file = File::open(&canonical).map_err(native_io_error)?;
        let before = file.metadata().map_err(native_io_error)?;
        let mut sha = Sha256::new();
        let mut block = [0u8; 16 * 1024];
        loop {
            let size = file.read(&mut block).map_err(native_io_error)?;
            if size == 0 {
                break;
            }
            sha.update(&block[..size]);
        }
        let actual = hex::encode(sha.finalize());
        if !actual.eq_ignore_ascii_case(&spec.expected_sha256) {
            return Err(SdkHostError::NativeLoad(
                "approved native plugin SHA-256 mismatch".into(),
            ));
        }
        let after = file.metadata().map_err(native_io_error)?;
        let current = fs::metadata(&canonical).map_err(native_io_error)?;
        if fs::canonicalize(&spec.absolute_path).map_err(native_io_error)? != canonical
            || !current.is_file()
            || before.len() != after.len()
            || after.len() != current.len()
            || before.modified().map_err(native_io_error)?
                != after.modified().map_err(native_io_error)?
            || after.modified().map_err(native_io_error)?
                != current.modified().map_err(native_io_error)?
        {
            return Err(SdkHostError::NativeLoad(
                "approved native plugin path or file changed during verification".into(),
            ));
        }
        // SAFETY: D-008 permits only this explicit operator trust manifest.
        // Identity is verified before loading, and the operator-controlled
        // canonical location disallows untrusted replacement or arbitrary code.
        unsafe { self.register_native(&canonical, spec.subscriptions.clone(), enable_snapshot) }
    }

    /// Load an explicitly selected trusted native library once at startup.
    ///
    /// # Safety
    /// The caller must authorize and trust the absolute library path and its
    /// C ABI implementation, including pointer provenance and synchronous
    /// callback/lifetime contracts. Native plugins are in-process, not sandboxed.
    /// The host retains the library until all callbacks and instance destruction
    /// finish; the native object stays on the owning tick thread.
    unsafe fn register_native(
        &mut self,
        path: &Path,
        subscriptions: EventSubscriptions,
        enable_snapshot: &SdkSnapshot,
    ) -> Result<HostCommandBatch, SdkHostError> {
        // R2 boundary: native loader lifetime and ABI checks; no native load on tick dispatch.
        // SAFETY: caller establishes trusted path and validates the external code contract.
        let native = unsafe { NativePlugin::load(path) }?;
        let id = native
            .id()
            .map_err(|error| SdkHostError::Plugin(error.to_string()))?;
        self.register(
            id,
            PluginHandle::Native(Box::new(native)),
            subscriptions,
            enable_snapshot,
        )
    }

    fn register(
        &mut self,
        id: String,
        mut plugin: PluginHandle,
        subscriptions: EventSubscriptions,
        snapshot: &SdkSnapshot,
    ) -> Result<HostCommandBatch, SdkHostError> {
        if id.is_empty()
            || id.len() > 64
            || !id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        {
            return Err(SdkHostError::InvalidPluginId(id));
        }
        if self.plugins.iter().any(|slot| slot.id == id) {
            return Err(SdkHostError::DuplicatePlugin(id));
        }
        let batch = plugin
            .enable(snapshot)
            .map_err(|error| SdkHostError::Plugin(error.to_string()))?;
        self.plugins.push(PluginSlot {
            id,
            subscriptions,
            plugin,
        });
        Ok(batch)
    }

    pub(super) fn dispatch(
        &mut self,
        event: &HostEvent,
        source: &dyn SnapshotSource,
        selection: Selection,
    ) -> Result<SdkDispatch, SdkHostError> {
        let mut output = SdkDispatch::default();
        let opcode = event.opcode();
        let mut eligible = Vec::new();
        for (index, slot) in self.plugins.iter().enumerate() {
            if !slot.subscriptions.includes(opcode) {
                continue;
            }
            match slot.plugin.policy(opcode) {
                Ok(policy) if selection.includes(policy.phase) => eligible.push((index, policy)),
                Ok(_) => {}
                Err(reason) => output.faults.push(CallbackFault {
                    plugin_id: slot.id.clone(),
                    reason: reason.to_string(),
                }),
            }
        }
        if eligible.is_empty() {
            return Ok(output);
        }
        eligible.sort_by_key(|(index, policy)| (policy.phase, policy.priority, *index));
        // Use the SDK's real bounded encoder to reject invalid event payloads
        // equally for static and native registrations (no fake static success).
        codec::encode_event(event)
            .map_err(|error| SdkHostError::InvalidEvent(error.to_string()))?;
        let snapshot = self.capture(source)?;
        let active = ActiveSnapshotGuard {
            slot: &mut self.active_snapshot,
        };
        let snapshot: &SdkSnapshot = active.slot.insert(snapshot);
        for (index, policy) in eligible {
            let cancelled = output.action == EventAction::Cancel;
            if cancelled && policy.ignore_cancelled {
                continue;
            }
            let state = EventContextState {
                cancelled,
                phase: policy.phase,
                priority: policy.priority,
            };
            let slot = &mut self.plugins[index];
            // An attempted callback can have plugin-local effects; never retry it.
            output.invoked_callbacks = output.invoked_callbacks.saturating_add(1);
            let reply = match slot.plugin.event(event, state, snapshot) {
                Ok(reply) => reply,
                Err(reason) => {
                    output.faults.push(CallbackFault {
                        plugin_id: slot.id.clone(),
                        reason: reason.to_string(),
                    });
                    continue;
                }
            };
            if state.phase == EventPhase::Monitor {
                let discarded = u64::try_from(reply.batch.commands().len())
                    .unwrap_or(u64::MAX)
                    .saturating_add(u64::from(reply.batch.dropped()));
                output.monitor_rejected_commands =
                    output.monitor_rejected_commands.saturating_add(discarded);
                continue;
            }
            if state.phase == EventPhase::PreCommit
                && event.cancellable()
                && reply.action == EventAction::Cancel
            {
                output.action = EventAction::Cancel;
            }
            if !reply.batch.commands().is_empty() || reply.batch.dropped() != 0 {
                output.batches.push(PluginCommands {
                    plugin_id: slot.id.clone(),
                    batch: reply.batch,
                });
            }
        }
        Ok(output)
    }

    fn capture(&mut self, source: &dyn SnapshotSource) -> Result<SdkSnapshot, SdkHostError> {
        self.metrics.capture_attempts = self.metrics.capture_attempts.saturating_add(1);
        match SdkSnapshot::capture(source, self.snapshot_capacity) {
            Ok(snapshot) => {
                self.metrics.capture_successes = self.metrics.capture_successes.saturating_add(1);
                Ok(snapshot)
            }
            Err(error) => {
                if matches!(error, SnapshotError::CapacityExceeded { .. }) {
                    self.metrics.overflow_failures =
                        self.metrics.overflow_failures.saturating_add(1);
                }
                Err(error.into())
            }
        }
    }

    /// Normal shutdown: export each real plugin state before disabling it.
    /// Persistence is the owning lifecycle's responsibility, not snapshot I/O.
    pub fn shutdown(mut self) -> Vec<PluginShutdown> {
        let mut output = Vec::with_capacity(self.plugins.len());
        for mut slot in self.plugins.drain(..).rev() {
            let state = slot
                .plugin
                .export_state()
                .map_err(|error| error.to_string());
            let disable = slot.plugin.disable().map_err(|error| error.to_string());
            output.push(PluginShutdown {
                plugin_id: slot.id,
                state,
                disable,
            });
        }
        output
    }
}

fn native_io_error(error: std::io::Error) -> SdkHostError {
    SdkHostError::NativeLoad(error.to_string())
}

fn catch_plugin<T>(operation: impl FnOnce() -> T) -> Result<T, CallbackError> {
    match catch_unwind(AssertUnwindSafe(operation)) {
        Ok(value) => Ok(value),
        Err(payload) => {
            // A hostile panic payload destructor may also panic.
            std::mem::forget(payload);
            Err(CallbackError::Panicked)
        }
    }
}

impl PluginHandle {
    fn enable(&mut self, snapshot: &SdkSnapshot) -> Result<HostCommandBatch, CallbackError> {
        match self {
            Self::Static(entry) => catch_plugin(|| {
                let mut ctx = PluginContext::new(snapshot);
                entry.on_enable(&mut ctx);
                ctx.finish().map_err(CallbackError::Context)
            })?,
            Self::Native(entry) => entry.enable(snapshot),
        }
    }

    fn policy(&self, opcode: u16) -> Result<EventDispatchPolicy, CallbackError> {
        match self {
            Self::Static(entry) => catch_plugin(|| entry.event_policy(opcode).normalized()),
            Self::Native(entry) => entry.policy(opcode),
        }
    }

    fn event(
        &mut self,
        event: &HostEvent,
        state: EventContextState,
        snapshot: &SdkSnapshot,
    ) -> Result<EventReply, CallbackError> {
        match self {
            Self::Static(entry) => catch_plugin(|| {
                let mut ctx = if state.phase == EventPhase::Monitor {
                    PluginContext::new_observer(snapshot)
                } else {
                    PluginContext::new(snapshot)
                };
                let action = entry.on_event_with_state(event, state, &mut ctx);
                ctx.finish()
                    .map(|batch| EventReply { action, batch })
                    .map_err(CallbackError::Context)
            })?,
            Self::Native(entry) => entry.event(event, state, snapshot),
        }
    }

    fn export_state(&self) -> Result<Vec<u8>, CallbackError> {
        match self {
            Self::Static(entry) => catch_plugin(|| entry.export_state()),
            Self::Native(entry) => entry.export_state(),
        }
    }

    fn disable(&mut self) -> Result<(), CallbackError> {
        match self {
            Self::Static(entry) => catch_plugin(|| entry.on_disable()),
            Self::Native(entry) => entry.disable(),
        }
    }
}

// R2 boundary: trusted in-process native ABI. All pointers remain callback-local
// except the plugin's own instance, whose library outlives every function call.
struct NativePlugin {
    instance: NonNull<c_void>,
    table: ArrowPluginVTable,
    extension: Option<ArrowPluginVTableExtended>,
    enabled: bool,
    _library: Library,
}

impl NativePlugin {
    unsafe fn load(path: &Path) -> Result<Self, SdkHostError> {
        if !path.is_absolute() {
            return Err(SdkHostError::NativeLoad(
                "an authorized absolute path is required".into(),
            ));
        }
        // SAFETY: the caller authorizes this trusted library and its constructors.
        let library = unsafe { Library::new(path) }
            .map_err(|error| SdkHostError::NativeLoad(error.to_string()))?;
        // SAFETY: trusted plugin contract provides exactly this exported symbol/signature.
        let raw = unsafe {
            let entry = library
                .get::<unsafe extern "C" fn() -> *const ArrowPluginVTable>(
                    c_abi::ENTRY_SYMBOL.as_bytes(),
                )
                .map_err(|error| SdkHostError::NativeLoad(error.to_string()))?;
            entry()
        };
        if raw.is_null() || !raw.is_aligned() {
            return Err(SdkHostError::NativeLoad(
                "invalid plugin vtable pointer".into(),
            ));
        }
        // SAFETY: the trusted entry returns at least the readable size field; it
        // remains valid while the library is retained. Check advertised size
        // before reading any further fields.
        let advertised_size = unsafe { raw.cast::<usize>().read() };
        if advertised_size < size_of::<ArrowPluginVTable>() {
            return Err(SdkHostError::NativeLoad(
                "plugin vtable prefix too small".into(),
            ));
        }
        // SAFETY: the trusted export guarantees advertised readable prefix bytes.
        let table = unsafe { raw.read() };
        if table.abi_major != ABI_MAJOR
            || table.abi_minor != ABI_MINOR
            || table.schema_hash != SCHEMA_HASH
            || table.create.is_none()
            || table.destroy.is_none()
            || table.on_enable.is_none()
            || table.on_disable.is_none()
            || table.on_event.is_none()
            || table.export_state.is_none()
            || table.import_state.is_none()
            || table.id.is_none()
        {
            return Err(SdkHostError::NativeLoad(
                "plugin ABI/version/schema/function mismatch".into(),
            ));
        }
        let extension = if advertised_size >= size_of::<ArrowPluginVTableExtended>() {
            // SAFETY: the extended ABI has equal alignment and the trusted size
            // covers every tail field. Absent pointers retain the legacy policy.
            let tail = unsafe { raw.cast::<ArrowPluginVTableExtended>().read() };
            (tail.event_policy.is_some() && tail.on_event_with_state.is_some()).then_some(tail)
        } else {
            None
        };
        let create = table
            .create
            .ok_or_else(|| SdkHostError::NativeLoad("missing create".into()))?;
        let instance = NonNull::new(create())
            .ok_or_else(|| SdkHostError::NativeLoad("plugin instance creation failed".into()))?;
        Ok(Self {
            instance,
            table,
            extension,
            enabled: false,
            _library: library,
        })
    }

    fn id(&self) -> Result<String, CallbackError> {
        let id = self
            .table
            .id
            .ok_or(CallbackError::MissingCallback("plugin id function"))?;
        let (code, bytes) = WriteSink::collect(|write, ctx| id(self.instance.as_ptr(), write, ctx));
        check_code(code)?;
        String::from_utf8(bytes).map_err(CallbackError::Utf8)
    }

    fn enable(&mut self, snapshot: &SdkSnapshot) -> Result<HostCommandBatch, CallbackError> {
        let enable = self
            .table
            .on_enable
            .ok_or(CallbackError::MissingCallback("plugin enable function"))?;
        let mut call = NativeCall {
            snapshot,
            reservation: None,
            fault: false,
        };
        let (code, bytes) = WriteSink::collect(|write, out| {
            enable(
                self.instance.as_ptr(),
                query_host,
                (&raw mut call).cast(),
                write,
                out,
            )
        });
        check_code(code)?;
        self.enabled = true;
        if call.fault {
            return Err(CallbackError::HostBoundaryFault("enable callback"));
        }
        codec::decode_batch(&bytes).map_err(CallbackError::Decode)
    }

    fn policy(&self, opcode: u16) -> Result<EventDispatchPolicy, CallbackError> {
        let Some(policy) = self.extension.and_then(|table| table.event_policy) else {
            return Ok(EventDispatchPolicy::default());
        };
        let (mut priority, mut phase, mut ignore) = (u8::MAX, u8::MAX, u8::MAX);
        check_code(policy(
            self.instance.as_ptr(),
            opcode,
            &mut priority,
            &mut phase,
            &mut ignore,
        ))?;
        let priority = c_abi::decode_event_priority(priority)
            .ok_or(CallbackError::InvalidNativeValue("event priority"))?;
        let phase = c_abi::decode_event_phase(phase)
            .ok_or(CallbackError::InvalidNativeValue("event phase"))?;
        if ignore > 1 {
            return Err(CallbackError::InvalidNativeValue("ignore_cancelled value"));
        }
        Ok(EventDispatchPolicy {
            priority,
            phase,
            ignore_cancelled: ignore == 1,
        }
        .normalized())
    }

    fn event(
        &mut self,
        event: &HostEvent,
        state: EventContextState,
        snapshot: &SdkSnapshot,
    ) -> Result<EventReply, CallbackError> {
        let frame = codec::encode_event(event).map_err(CallbackError::Encode)?;
        let mut call = NativeCall {
            snapshot,
            reservation: None,
            fault: false,
        };
        if let Some(callback) = self.extension.and_then(|table| table.on_event_with_state) {
            let host = ArrowHostVTable {
                struct_size: size_of::<ArrowHostVTable>(),
                abi_major: c_abi::HOST_EVENT_ABI_MAJOR,
                abi_minor: c_abi::HOST_EVENT_ABI_MINOR,
                query: Some(query_host),
                reserve_batch: Some(reserve_batch),
            };
            let (mut action, mut batch_ptr, mut batch_len) = (u8::MAX, ptr::null_mut(), 0usize);
            check_code(callback(
                self.instance.as_ptr(),
                &host,
                (&raw mut call).cast(),
                frame.as_bytes().as_ptr(),
                frame.as_bytes().len(),
                u8::from(state.cancelled),
                state.phase as u8,
                state.priority as u8,
                &mut action,
                &mut batch_ptr,
                &mut batch_len,
            ))?;
            if call.fault {
                return Err(CallbackError::HostBoundaryFault("event"));
            }
            let reservation = call.reservation.ok_or(CallbackError::MissingReservation)?;
            if batch_ptr.cast_const() != reservation.as_ptr() || batch_len != reservation.len() {
                return Err(CallbackError::ForeignReservation);
            }
            let action = match action {
                0 => EventAction::Continue,
                1 => EventAction::Cancel,
                _ => return Err(CallbackError::InvalidNativeValue("event action")),
            };
            let batch = codec::decode_batch(&reservation).map_err(CallbackError::Decode)?;
            Ok(EventReply { action, batch })
        } else {
            let callback = self
                .table
                .on_event
                .ok_or(CallbackError::MissingCallback("native event callback"))?;
            let (code, bytes) = WriteSink::collect(|write, out| {
                callback(
                    self.instance.as_ptr(),
                    ArrowSlice::new(frame.as_bytes()),
                    query_host,
                    (&raw mut call).cast(),
                    write,
                    out,
                )
            });
            check_code(code)?;
            if call.fault {
                return Err(CallbackError::HostBoundaryFault("event"));
            }
            codec::decode_event_reply(&bytes, event.opcode()).map_err(CallbackError::Decode)
        }
    }

    fn export_state(&self) -> Result<Vec<u8>, CallbackError> {
        let callback = self
            .table
            .export_state
            .ok_or(CallbackError::MissingCallback("native state export"))?;
        let (code, bytes) =
            WriteSink::collect(|write, out| callback(self.instance.as_ptr(), write, out));
        check_code(code)?;
        Ok(bytes)
    }

    fn disable(&mut self) -> Result<(), CallbackError> {
        if !self.enabled {
            return Ok(());
        }
        self.enabled = false;
        let callback = self
            .table
            .on_disable
            .ok_or(CallbackError::MissingCallback("native disable callback"))?;
        check_code(callback(self.instance.as_ptr()))
    }
}

impl Drop for NativePlugin {
    fn drop(&mut self) {
        if let Err(error) = self.disable() {
            tracing::warn!(%error, "native plugin disable failed");
        }
        if let Some(destroy) = self.table.destroy {
            let code = destroy(self.instance.as_ptr());
            if code != ARROW_OK {
                tracing::warn!(code, "native plugin destruction failed");
            }
        }
        // Library drops last, after the instance and every callback are finished.
    }
}

fn check_code(code: i32) -> Result<(), CallbackError> {
    if code == ARROW_OK {
        Ok(())
    } else {
        Err(CallbackError::Status(code))
    }
}

struct NativeCall<'a> {
    snapshot: &'a SdkSnapshot,
    reservation: Option<Vec<u8>>,
    fault: bool,
}

// R2 boundary: a synchronous native call receives a pointer to its live local
// context, never a pointer to mutable engine state. No callback retains it.
extern "C" fn query_host(
    ctx: *mut c_void,
    request: ArrowSlice,
    write: ArrowWriteFn,
    out: *mut c_void,
) -> i32 {
    c_abi::guard(|| {
        let call = ctx.cast::<NativeCall<'_>>();
        if call.is_null() || !call.is_aligned() {
            return ARROW_ERR_INVALID;
        }
        // SAFETY: the trusted ABI calls synchronously with exclusive access to
        // this live call context and a readable request slice. No reentrancy.
        let call = unsafe { &mut *call };
        let result = (|| {
            if request.len > c_abi::MAX_OUTPUT {
                return ARROW_ERR_INVALID;
            }
            // SAFETY: trusted native caller keeps the input valid for this call.
            let Some(bytes) = (unsafe { request.bytes() }) else {
                return ARROW_ERR_INVALID;
            };
            let Ok((id, query)) = codec::decode_query(bytes) else {
                return ARROW_ERR_CODEC;
            };
            let reply = match call.snapshot.query(&query) {
                Ok(reply) => reply,
                Err(ContextFault::Query(code)) => return code,
                Err(ContextFault::Encode(_)) => return ARROW_ERR_CODEC,
            };
            let Ok(frame) = codec::encode_reply(&reply, id) else {
                return ARROW_ERR_CODEC;
            };
            write(out, frame.as_bytes().as_ptr(), frame.as_bytes().len())
        })();
        if result != ARROW_OK {
            call.fault = true;
        }
        result
    })
}

// R2 boundary: a single bounded host-owned allocation for one extended event.
extern "C" fn reserve_batch(ctx: *mut c_void, len: usize) -> *mut u8 {
    match catch_unwind(AssertUnwindSafe(|| {
        let call = ctx.cast::<NativeCall<'_>>();
        if call.is_null() || !call.is_aligned() {
            return ptr::null_mut();
        }
        // SAFETY: callback has exclusive synchronous access to the live call
        // context; reservation storage cannot alias the borrowed snapshot.
        let call = unsafe { &mut *call };
        if !(codec::HEADER_LEN..=c_abi::MAX_OUTPUT).contains(&len) || call.reservation.is_some() {
            call.fault = true;
            return ptr::null_mut();
        }
        let mut buffer = Vec::new();
        if buffer.try_reserve_exact(len).is_err() {
            call.fault = true;
            return ptr::null_mut();
        }
        buffer.resize(len, 0u8);
        let allocation = buffer.as_mut_ptr();
        call.reservation = Some(buffer);
        allocation
    })) {
        Ok(pointer) => pointer,
        Err(payload) => {
            std::mem::forget(payload);
            ptr::null_mut()
        }
    }
}
