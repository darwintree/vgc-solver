//! Node-API session entry points. No JS calls while a solver lock is held.
use super::*;
use crate::abi_solver::{decode_advance_options, decode_session_options, encode_session_snapshot};
use crate::solver::search::SolverSession;

extern "C" {
    fn napi_create_bigint_uint64(env: napi_env, value: u64, result: *mut napi_value)
        -> napi_status;
    fn napi_get_value_bigint_uint64(
        env: napi_env,
        value: napi_value,
        result: *mut u64,
        lossless: *mut bool,
    ) -> napi_status;
    fn napi_add_env_cleanup_hook(
        env: napi_env,
        hook: extern "C" fn(*mut c_void),
        data: *mut c_void,
    ) -> napi_status;
}

extern "C" fn cleanup(env: *mut c_void) {
    let _ = std::panic::catch_unwind(|| handles::cleanup(env as usize));
    let _ = std::panic::catch_unwind(crate::solver::reclaim::drain);
}

pub(super) unsafe fn register(env: napi_env, exports: napi_value) -> bool {
    // The environment pointer is only an identity token, never dereferenced.
    napi_add_env_cleanup_hook(env, cleanup, env) == NAPI_OK
        && handles::register(env as usize).is_ok()
        && export_fn(env, exports, b"createSessionNative\0", create)
        && export_fn(env, exports, b"advanceSessionNative\0", advance)
        && export_fn(env, exports, b"snapshotSessionNative\0", snapshot)
        && export_fn(env, exports, b"closeSessionNative\0", close)
        && export_fn(env, exports, b"closeSessionSyncNative\0", close_sync)
        && export_fn(env, exports, b"liveSessionCount\0", live_count)
}

unsafe fn handle(env: napi_env, value: napi_value) -> Result<u64, &'static str> {
    let mut id = 0;
    let mut lossless = false;
    if napi_get_value_bigint_uint64(env, value, &mut id, &mut lossless) != NAPI_OK || !lossless {
        return Err("Invalid session handle, expected a lossless uint64 BigInt");
    }
    Ok(id)
}

enum CallbackError {
    Type(&'static str),
    Native(String),
}

impl From<&'static str> for CallbackError {
    fn from(msg: &'static str) -> Self {
        Self::Native(msg.into())
    }
}

impl From<crate::abi::AbiError> for CallbackError {
    fn from(err: crate::abi::AbiError) -> Self {
        Self::Native(err.to_string())
    }
}

unsafe fn invoke<const N: usize>(
    env: napi_env,
    info: napi_callback_info,
    f: impl FnOnce([napi_value; N]) -> Result<napi_value, CallbackError>,
) -> napi_value {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let mut args = [ptr::null_mut(); N];
        let mut argc = N;
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            args.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
            || argc < N
        {
            return Err("Missing native session arguments".into());
        }
        f(args)
    }));
    match result {
        Ok(Ok(value)) => value,
        Ok(Err(CallbackError::Type(msg))) => throw_type_error(env, msg),
        Ok(Err(CallbackError::Native(msg))) => throw_error(env, &msg),
        Err(_) => throw_error(env, "Panic in native session callback"),
    }
}

extern "C" fn create(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[ctx, state, options]| {
            let bytes = |v| extract_u8_slice(env, v).map_err(CallbackError::Type);
            let ctx = decode_static_context(bytes(ctx)?)?;
            let state = decode_persistent_state(bytes(state)?)?;
            let options = decode_session_options(bytes(options)?)?;
            let report = check_admission(&ctx);
            if !report.supported {
                return Err(CallbackError::Native(format!(
                    "Battle not admitted by native solver: {}",
                    report.reason
                )));
            }
            let id = handles::insert(env as usize, SolverSession::new(ctx, state, options))?;
            let mut value = ptr::null_mut();
            if napi_create_bigint_uint64(env, id, &mut value) != NAPI_OK {
                handles::close(env as usize, id)?;
                return Err("Failed to create native session handle".into());
            }
            Ok(value)
        })
    }
}

extern "C" fn advance(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[id, options]| {
            let id = handle(env, id)?;
            let options = decode_advance_options(
                extract_u8_slice(env, options).map_err(CallbackError::Type)?,
            )?;
            let bytes = handles::with_session(env as usize, id, |s| {
                Ok(encode_session_snapshot(&s.advance(options)?))
            })?;
            Ok(create_js_buffer(env, &bytes)?)
        })
    }
}

extern "C" fn snapshot(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[id]| {
            let bytes = handles::with_session(env as usize, handle(env, id)?, |s| {
                Ok(encode_session_snapshot(&s.snapshot()))
            })?;
            Ok(create_js_buffer(env, &bytes)?)
        })
    }
}

extern "C" fn close(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[id]| {
            let closed = handles::close(env as usize, handle(env, id)?)?;
            Ok(create_js_bool(env, closed)?)
        })
    }
}

extern "C" fn close_sync(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[id]| {
            let closed = handles::close_sync(env as usize, handle(env, id)?)?;
            Ok(create_js_bool(env, closed)?)
        })
    }
}

// Internal diagnostic for observing environment cleanup across Workers.
extern "C" fn live_count(env: napi_env, info: napi_callback_info) -> napi_value {
    unsafe {
        invoke(env, info, |[]| {
            Ok(create_js_f64(env, handles::live_count() as f64)?)
        })
    }
}
