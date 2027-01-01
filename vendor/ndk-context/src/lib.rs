//! Provides a stable api to rust crates for interfacing with the Android platform. It is
//! initialized by the runtime, usually [__ndk-glue__](https://crates.io/ndk-glue),
//! but could also be initialized by Java or Kotlin code when embedding in an existing Android
//! project.
//!
//! Vendored from ndk-context 0.1.1 with nostr.blue modifications (see the
//! `initialize_android_context` / `release_android_context` doc comments):
//! on Android, `initialize_android_context` promotes the caller-supplied
//! `Context` once per `JavaVM` to an independently owned JNI `GlobalRef` of
//! `context.getApplicationContext()`, so `android_context().context()` stays
//! valid for the entire OS process across Activity destruction/recreation.
//!
//! Because `android_context().context()` holds process-lifetime
//! `ApplicationContext` rather than a transient `Activity`, callers on
//! Dioxus 0.7.10 must never call `manganis::android::with_activity` (use
//! `MainActivity` / `BiometricLockHelper` for Activity-scoped operations).
//!
//! ```no_run
//! let ctx = ndk_context::android_context();
//! let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }?;
//! let env = vm.attach_current_thread();
//! let class_ctx = env.find_class("android/content/Context")?;
//! let audio_service = env.get_static_field(class_ctx, "AUDIO_SERVICE", "Ljava/lang/String;")?;
//! let audio_manager = env
//!     .call_method(
//!         ctx.context() as jni::sys::jobject,
//!         "getSystemService",
//!         "(Ljava/lang/String;)Ljava/lang/Object;",
//!         &[audio_service],
//!     )?
//!     .l()?;
//! ```
#![deny(unsafe_op_in_unsafe_fn)]
use std::ffi::c_void;
use std::sync::RwLock;

/// Wrapper allowing `AndroidContext` raw JNI handles (`JavaVM*` and an owned
/// process-lifetime `ApplicationContext` JNI `GlobalRef`) to be shared across
/// threads safely for the duration of the Android process.
#[derive(Clone, Copy, Debug)]
struct SendSyncAndroidContext(AndroidContext);

// SAFETY: `JavaVM*` is process-global and thread-safe per JNI specification;
// `context_jobject` is an independently owned JNI GlobalRef to the process
// `ApplicationContext` (never freed while the process is alive).
unsafe impl Send for SendSyncAndroidContext {}
unsafe impl Sync for SendSyncAndroidContext {}

static ANDROID_CONTEXT: RwLock<Option<SendSyncAndroidContext>> = RwLock::new(None);

#[cfg(target_os = "android")]
struct AttachedEnvGuard {
    vm: *mut jni_sys::JavaVM,
    invoke: *const jni_sys::JNIInvokeInterface_,
    env: *mut jni_sys::JNIEnv,
    fns: *const jni_sys::JNINativeInterface_,
    attached_here: bool,
}

#[cfg(target_os = "android")]
impl AttachedEnvGuard {
    /// Acquire a `JNIEnv*` for the current thread via `GetEnv`, attaching only
    /// when `JNI_EDETACHED` so an already-attached thread (such as the Android
    /// main/UI thread) is never detached on drop.
    unsafe fn acquire(java_vm: *mut c_void) -> Option<Self> {
        use jni_sys::{JNIEnv, JavaVM, JNI_EDETACHED, JNI_OK, JNI_VERSION_1_6};
        use std::ptr;

        let vm = java_vm.cast::<JavaVM>();
        if vm.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `java_vm` is a valid `JavaVM*`.
        let invoke_ptr = unsafe { *vm };
        if invoke_ptr.is_null() {
            return None;
        }
        let invoke = unsafe { &*invoke_ptr };

        let mut env_void: *mut c_void = ptr::null_mut();
        let mut attached_here = false;

        let get_env = invoke.GetEnv?;
        let status = unsafe { get_env(vm, &mut env_void, JNI_VERSION_1_6) };
        if status == JNI_EDETACHED {
            let attach = invoke.AttachCurrentThread?;
            if unsafe { attach(vm, &mut env_void, ptr::null_mut()) } != JNI_OK {
                return None;
            }
            attached_here = true;
        } else if status != JNI_OK {
            return None;
        }

        let env = env_void.cast::<JNIEnv>();
        let fns = if env.is_null() {
            ptr::null()
        } else {
            unsafe { *env }
        };
        if fns.is_null() {
            if let (true, Some(detach)) = (attached_here, invoke.DetachCurrentThread) {
                unsafe { detach(vm) };
            }
            return None;
        }

        Some(Self {
            vm,
            invoke: invoke_ptr,
            env,
            fns,
            attached_here,
        })
    }
}

#[cfg(target_os = "android")]
impl Drop for AttachedEnvGuard {
    fn drop(&mut self) {
        if !self.attached_here {
            return;
        }
        // SAFETY: `self.invoke` and `self.vm` were validated in `acquire`, and
        // `self.attached_here` is true only when this guard attached the thread.
        let invoke = unsafe { &*self.invoke };
        if let Some(detach) = invoke.DetachCurrentThread {
            unsafe { detach(self.vm) };
        }
    }
}

#[cfg(target_os = "android")]
unsafe fn clear_exception_if_pending(
    env: *mut jni_sys::JNIEnv,
    fns: &jni_sys::JNINativeInterface_,
) -> bool {
    let has_exc = fns
        .ExceptionCheck
        .is_some_and(|f| unsafe { f(env) != jni_sys::JNI_FALSE });
    if !has_exc {
        return false;
    }
    if let Some(clear) = fns.ExceptionClear {
        unsafe { clear(env) };
    }
    true
}

/// Resolve `context.getApplicationContext()` inside an active JNI local frame.
/// Falls back to `ctx_obj` unchanged if lookup or invocation throws or returns null.
#[cfg(target_os = "android")]
unsafe fn resolve_application_context(
    env: *mut jni_sys::JNIEnv,
    fns: &jni_sys::JNINativeInterface_,
    ctx_obj: jni_sys::jobject,
) -> jni_sys::jobject {
    use std::os::raw::c_char;

    let Some(get_object_class) = fns.GetObjectClass else {
        return ctx_obj;
    };
    let cls = unsafe { get_object_class(env, ctx_obj) };
    if unsafe { clear_exception_if_pending(env, fns) } || cls.is_null() {
        return ctx_obj;
    }

    let Some(get_method_id) = fns.GetMethodID else {
        return ctx_obj;
    };
    let method_name = b"getApplicationContext\0".as_ptr().cast::<c_char>();
    let method_sig = b"()Landroid/content/Context;\0".as_ptr().cast::<c_char>();
    let mid = unsafe { get_method_id(env, cls, method_name, method_sig) };
    if unsafe { clear_exception_if_pending(env, fns) } || mid.is_null() {
        return ctx_obj;
    }

    let Some(call_obj_a) = fns.CallObjectMethodA else {
        return ctx_obj;
    };
    let no_args: [jni_sys::jvalue; 0] = [];
    let app_ctx = unsafe { call_obj_a(env, ctx_obj, mid, no_args.as_ptr()) };
    if unsafe { clear_exception_if_pending(env, fns) } || app_ctx.is_null() {
        return ctx_obj;
    }

    app_ctx
}

/// Promote `context_jobject` to an independently owned JNI `GlobalRef` pointing
/// to `context.getApplicationContext()` (falling back to `NewGlobalRef(context_jobject)`
/// if `getApplicationContext()` fails).
#[cfg(target_os = "android")]
unsafe fn promote_to_app_global_ref(
    java_vm: *mut c_void,
    context_jobject: *mut c_void,
) -> Option<*mut c_void> {
    use jni_sys::{jobject, JNI_OK};
    use std::ptr;

    let guard = unsafe { AttachedEnvGuard::acquire(java_vm) }?;
    let env = guard.env;
    // SAFETY: `guard.fns` was checked non-null in `AttachedEnvGuard::acquire`.
    let fns = unsafe { &*guard.fns };
    let ctx_obj: jobject = context_jobject.cast();
    let new_global_ref = fns.NewGlobalRef?;

    let pushed = fns
        .PushLocalFrame
        .is_some_and(|f| unsafe { f(env, 8) == JNI_OK });

    let mut global_ref: jobject = ptr::null_mut();
    if pushed {
        let target_obj = unsafe { resolve_application_context(env, fns, ctx_obj) };
        let candidate = unsafe { new_global_ref(env, target_obj) };
        if !unsafe { clear_exception_if_pending(env, fns) } && !candidate.is_null() {
            global_ref = candidate;
        } else if target_obj != ctx_obj {
            let fallback = unsafe { new_global_ref(env, ctx_obj) };
            if !unsafe { clear_exception_if_pending(env, fns) } && !fallback.is_null() {
                global_ref = fallback;
            }
        }
        if let Some(pop_local_frame) = fns.PopLocalFrame {
            unsafe { pop_local_frame(env, ptr::null_mut()) };
        }
    } else {
        let _ = unsafe { clear_exception_if_pending(env, fns) };
        let fallback = unsafe { new_global_ref(env, ctx_obj) };
        if !unsafe { clear_exception_if_pending(env, fns) } && !fallback.is_null() {
            global_ref = fallback;
        }
    }

    if global_ref.is_null() {
        None
    } else {
        Some(global_ref.cast())
    }
}

#[cfg(target_os = "android")]
unsafe fn delete_global_ref(java_vm: *mut c_void, global_ref: *mut c_void) {
    if global_ref.is_null() {
        return;
    }
    let guard_opt = unsafe { AttachedEnvGuard::acquire(java_vm) };
    let Some(guard) = guard_opt else {
        return;
    };
    // SAFETY: `guard.fns` was checked non-null in `AttachedEnvGuard::acquire`.
    let fns = unsafe { &*guard.fns };
    if let Some(delete_fn) = fns.DeleteGlobalRef {
        unsafe { delete_fn(guard.env, global_ref.cast()) };
        let _ = unsafe { clear_exception_if_pending(guard.env, fns) };
    }
}

/// [`AndroidContext`] provides the pointers required to interface with the jni on Android
/// platforms.
#[derive(Clone, Copy, Debug)]
pub struct AndroidContext {
    java_vm: *mut c_void,
    context_jobject: *mut c_void,
}

impl AndroidContext {
    /// A handle to the `JavaVM` object.
    ///
    /// Usage with [__jni__](https://crates.io/crates/jni) crate:
    /// ```no_run
    /// let ctx = ndk_context::android_context();
    /// let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }?;
    /// let env = vm.attach_current_thread();
    /// ```
    pub fn vm(self) -> *mut c_void {
        self.java_vm
    }

    /// A handle to an [android.content.Context](https://developer.android.com/reference/android/content/Context).
    ///
    /// nostr.blue modification: on Android this is an independently owned
    /// process-lifetime `GlobalRef` to `ApplicationContext` (not a transient
    /// `Activity`). Do not cast it to `Activity` or call
    /// `manganis::android::with_activity` on Dioxus 0.7.10.
    ///
    /// Usage with [__jni__](https://crates.io/crates/jni) crate:
    /// ```no_run
    /// let ctx = ndk_context::android_context();
    /// let vm = unsafe { jni::JavaVM::from_raw(ctx.vm().cast()) }?;
    /// let env = vm.attach_current_thread();
    /// let class_ctx = env.find_class("android/content/Context")?;
    /// let audio_service = env.get_static_field(class_ctx, "AUDIO_SERVICE", "Ljava/lang/String;")?;
    /// let audio_manager = env
    ///     .call_method(
    ///         ctx.context() as jni::sys::jobject,
    ///         "getSystemService",
    ///         "(Ljava/lang/String;)Ljava/lang/Object;",
    ///         &[audio_service],
    ///     )?
    ///     .l()?;
    /// ```
    pub fn context(self) -> *mut c_void {
        self.context_jobject
    }
}

/// Main entry point to this crate. Returns an [`AndroidContext`].
pub fn android_context() -> AndroidContext {
    ANDROID_CONTEXT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .expect("android context was not initialized")
        .0
}

/// Initializes the [`AndroidContext`]. [`AndroidContext`] is initialized by [__ndk-glue__](https://crates.io/crates/ndk-glue)
/// before `main` is called.
///
/// # Safety
///
/// The pointers must be valid and this function must be called at least once before `main` is
/// called.
///
/// nostr.blue modification: idempotent once-per-VM promotion to an independently
/// owned `GlobalRef` of `context.getApplicationContext()`. Because `wry::MainPipe`
/// deletes the Activity `GlobalRef` on `OnDestroy` when Android destroys or
/// recreates an Activity, caching the unowned Activity pointer causes JNI
/// Use-After-Free / CheckJNI aborts on worker threads. Promoting once per
/// `JavaVM` to an owned `ApplicationContext` `GlobalRef` keeps `context()` valid
/// for the lifetime of the OS process without leaking `GlobalRef`s across
/// Activity recreations. Never call `manganis::android::with_activity` on
/// Dioxus 0.7.10.
pub unsafe fn initialize_android_context(java_vm: *mut c_void, context_jobject: *mut c_void) {
    if java_vm.is_null() || context_jobject.is_null() {
        return;
    }

    {
        let guard = ANDROID_CONTEXT.read().unwrap_or_else(|e| e.into_inner());
        if matches!(
            *guard,
            Some(existing) if existing.0.java_vm == java_vm && !existing.0.context_jobject.is_null()
        ) {
            return;
        }
    }

    #[cfg(target_os = "android")]
    let promoted_ref = unsafe { promote_to_app_global_ref(java_vm, context_jobject) };
    #[cfg(target_os = "android")]
    let stored_context = promoted_ref.unwrap_or(context_jobject);
    #[cfg(not(target_os = "android"))]
    let stored_context = context_jobject;

    let mut guard = ANDROID_CONTEXT.write().unwrap_or_else(|e| e.into_inner());
    if matches!(
        *guard,
        Some(existing) if existing.0.java_vm == java_vm && !existing.0.context_jobject.is_null()
    ) {
        #[cfg(target_os = "android")]
        if let Some(extra_ref) = promoted_ref {
            unsafe { delete_global_ref(java_vm, extra_ref) };
        }
        return;
    }

    *guard = Some(SendSyncAndroidContext(AndroidContext {
        java_vm,
        context_jobject: stored_context,
    }));
}

/// Removes the [`AndroidContext`]. It is released by [__ndk-glue__](https://crates.io/crates/ndk-glue)
/// when the activity is finished and destroyed.
///
/// # Safety
///
/// This function must only be called after [`initialize_android_context()`],
/// when the activity is subsequently destroyed according to Android.
///
/// nostr.blue modification: safe no-op. `ANDROID_CONTEXT` holds an independently
/// owned process-lifetime `ApplicationContext` `GlobalRef` that outlives any
/// single Activity (foreground services and replacement Activities continue to
/// run in the same process). Clearing or deleting it on Activity `onDestroy`
/// would break concurrent JNI consumers; it is intentionally retained until
/// process exit.
pub unsafe fn release_android_context() {
    // Intentionally empty — see doc comment above.
}
