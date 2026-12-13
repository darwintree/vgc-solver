//! Minimal zero-dependency Node-API v8 C-ABI FFI bridge.
//! Dynamically links against Node's exported `napi_*` symbols.

#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void, CString};
use std::panic::AssertUnwindSafe;
use std::ptr;

use std::sync::Arc;
use std::time::Instant;

use crate::abi::{
    decode_persistent_state, decode_side_action, decode_static_context, encode_persistent_state,
    encode_side_action_list, encode_static_context, ABI_VERSION,
};
use crate::abi_solver::{decode_solve_options, encode_solve_result};
use crate::engine::{check_admission, legal_side_actions, step_battle};
use crate::solver::search::solve_bounded;
use crate::state::TurnScratch;

type napi_env = *mut c_void;
type napi_value = *mut c_void;
type napi_callback_info = *mut c_void;
type napi_status = i32;
type napi_typedarray_type = i32;
type napi_callback = extern "C" fn(napi_env, napi_callback_info) -> napi_value;

const NAPI_OK: napi_status = 0;
const NAPI_UINT8_ARRAY: napi_typedarray_type = 1;
const NAPI_AUTO_LENGTH: usize = usize::MAX;

extern "C" {
    fn napi_get_cb_info(
        env: napi_env,
        cbinfo: napi_callback_info,
        argc: *mut usize,
        argv: *mut napi_value,
        this_arg: *mut napi_value,
        data: *mut *mut c_void,
    ) -> napi_status;

    fn napi_is_buffer(env: napi_env, value: napi_value, result: *mut bool) -> napi_status;
    fn napi_get_buffer_info(
        env: napi_env,
        value: napi_value,
        data: *mut *mut c_void,
        length: *mut usize,
    ) -> napi_status;

    fn napi_is_typedarray(env: napi_env, value: napi_value, result: *mut bool) -> napi_status;
    fn napi_get_typedarray_info(
        env: napi_env,
        typedarray: napi_value,
        array_type: *mut napi_typedarray_type,
        length: *mut usize,
        data: *mut *mut c_void,
        arraybuffer: *mut napi_value,
        byte_offset: *mut usize,
    ) -> napi_status;

    fn napi_create_buffer_copy(
        env: napi_env,
        length: usize,
        data: *const c_void,
        result_data: *mut *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;

    fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_create_array_with_length(
        env: napi_env,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_set_element(
        env: napi_env,
        object: napi_value,
        index: u32,
        value: napi_value,
    ) -> napi_status;
    fn napi_set_named_property(
        env: napi_env,
        object: napi_value,
        utf8name: *const c_char,
        value: napi_value,
    ) -> napi_status;

    fn napi_create_string_utf8(
        env: napi_env,
        str_ptr: *const c_char,
        length: usize,
        result: *mut napi_value,
    ) -> napi_status;
    fn napi_create_uint32(env: napi_env, value: u32, result: *mut napi_value) -> napi_status;
    fn napi_create_double(env: napi_env, value: f64, result: *mut napi_value) -> napi_status;
    fn napi_get_value_uint32(env: napi_env, value: napi_value, result: *mut u32) -> napi_status;
    fn napi_get_null(env: napi_env, result: *mut napi_value) -> napi_status;
    fn napi_get_boolean(env: napi_env, value: bool, result: *mut napi_value) -> napi_status;
    fn napi_create_function(
        env: napi_env,
        utf8name: *const c_char,
        length: usize,
        cb: napi_callback,
        data: *mut c_void,
        result: *mut napi_value,
    ) -> napi_status;

    fn napi_throw_error(env: napi_env, code: *const c_char, msg: *const c_char) -> napi_status;
    fn napi_throw_type_error(env: napi_env, code: *const c_char, msg: *const c_char)
        -> napi_status;
}

unsafe fn throw_error(env: napi_env, msg: &str) -> napi_value {
    let cmsg = CString::new(msg).unwrap_or_else(|_| CString::new("Native error").unwrap());
    napi_throw_error(env, ptr::null(), cmsg.as_ptr());
    ptr::null_mut()
}

unsafe fn throw_type_error(env: napi_env, msg: &str) -> napi_value {
    let cmsg = CString::new(msg).unwrap_or_else(|_| CString::new("Invalid argument").unwrap());
    napi_throw_type_error(env, ptr::null(), cmsg.as_ptr());
    ptr::null_mut()
}

unsafe fn extract_u8_slice<'a>(env: napi_env, val: napi_value) -> Result<&'a [u8], &'static str> {
    let mut is_buf = false;
    if napi_is_buffer(env, val, &mut is_buf) == NAPI_OK && is_buf {
        let mut data: *mut c_void = ptr::null_mut();
        let mut len: usize = 0;
        if napi_get_buffer_info(env, val, &mut data, &mut len) != NAPI_OK {
            return Err("Failed to read Buffer info");
        }
        if len == 0 {
            return Ok(&[]);
        }
        if data.is_null() {
            return Err("Buffer data pointer is null");
        }
        return Ok(std::slice::from_raw_parts(data as *const u8, len));
    }

    let mut is_ta = false;
    if napi_is_typedarray(env, val, &mut is_ta) == NAPI_OK && is_ta {
        let mut ta_type: napi_typedarray_type = 0;
        let mut len: usize = 0;
        let mut data: *mut c_void = ptr::null_mut();
        let mut ab: napi_value = ptr::null_mut();
        let mut byte_offset: usize = 0;
        if napi_get_typedarray_info(
            env,
            val,
            &mut ta_type,
            &mut len,
            &mut data,
            &mut ab,
            &mut byte_offset,
        ) != NAPI_OK
        {
            return Err("Failed to read TypedArray info");
        }
        if ta_type != NAPI_UINT8_ARRAY {
            return Err("Expected Uint8Array or Buffer");
        }
        if len == 0 {
            return Ok(&[]);
        }
        if data.is_null() {
            return Err("TypedArray data pointer is null");
        }
        return Ok(std::slice::from_raw_parts(data as *const u8, len));
    }

    Err("Expected Uint8Array or Buffer")
}

unsafe fn create_js_string(env: napi_env, s: &str) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_string_utf8(env, s.as_ptr() as *const c_char, s.len(), &mut out) != NAPI_OK {
        return Err("Failed to create JS string");
    }
    Ok(out)
}

unsafe fn create_js_u32(env: napi_env, v: u32) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_uint32(env, v, &mut out) != NAPI_OK {
        return Err("Failed to create JS uint32");
    }
    Ok(out)
}

unsafe fn create_js_f64(env: napi_env, v: f64) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    if napi_create_double(env, v, &mut out) != NAPI_OK {
        return Err("Failed to create JS double");
    }
    Ok(out)
}

unsafe fn create_js_null(env: napi_env) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    if napi_get_null(env, &mut out) != NAPI_OK {
        return Err("Failed to create JS null");
    }
    Ok(out)
}

unsafe fn extract_u32(env: napi_env, val: napi_value) -> Result<u32, &'static str> {
    let mut out: u32 = 0;
    if napi_get_value_uint32(env, val, &mut out) != NAPI_OK {
        return Err("Expected uint32 number");
    }
    Ok(out)
}

unsafe fn create_js_bool(env: napi_env, v: bool) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    if napi_get_boolean(env, v, &mut out) != NAPI_OK {
        return Err("Failed to create JS boolean");
    }
    Ok(out)
}

unsafe fn create_js_buffer(env: napi_env, bytes: &[u8]) -> Result<napi_value, &'static str> {
    let mut out: napi_value = ptr::null_mut();
    let mut copied_ptr: *mut c_void = ptr::null_mut();
    let src = if bytes.is_empty() {
        ptr::null()
    } else {
        bytes.as_ptr() as *const c_void
    };
    if napi_create_buffer_copy(env, bytes.len(), src, &mut copied_ptr, &mut out) != NAPI_OK {
        return Err("Failed to create JS Buffer");
    }
    Ok(out)
}

unsafe fn set_prop(
    env: napi_env,
    obj: napi_value,
    name: &[u8], // null-terminated
    val: napi_value,
) -> Result<(), &'static str> {
    if napi_set_named_property(env, obj, name.as_ptr() as *const c_char, val) != NAPI_OK {
        return Err("Failed to set JS property");
    }
    Ok(())
}

/// `nativeEngineInfo() -> { version: string, abiVersion: number, threadsAvailable: number }`
extern "C" fn js_native_engine_info(env: napi_env, _info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut obj: napi_value = ptr::null_mut();
        if napi_create_object(env, &mut obj) != NAPI_OK {
            return throw_error(env, "Failed to create object");
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);

        let ver = match create_js_string(env, env!("CARGO_PKG_VERSION")) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let abi = match create_js_u32(env, ABI_VERSION as u32) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let thr = match create_js_u32(env, threads) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };

        if let Err(e) = set_prop(env, obj, b"version\0", ver)
            .and_then(|_| set_prop(env, obj, b"abiVersion\0", abi))
            .and_then(|_| set_prop(env, obj, b"threadsAvailable\0", thr))
        {
            return throw_error(env, e);
        }
        obj
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in nativeEngineInfo") },
    }
}

/// `roundTripContextAndState(ctxBuf, stateBuf) -> { ctxBuf, stateBuf, stateHashHex, activeCount, teamSizes }`
extern "C" fn js_round_trip_context_and_state(
    env: napi_env,
    info: napi_callback_info,
) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 2;
        let mut argv: [napi_value; 2] = [ptr::null_mut(); 2];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 2 {
            return throw_type_error(
                env,
                "roundTripContextAndState requires (ctxBuf: Uint8Array, stateBuf: Uint8Array)",
            );
        }

        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let state_bytes = match extract_u8_slice(env, argv[1]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };

        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => c,
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };
        let state = match decode_persistent_state(state_bytes) {
            Ok(s) => s,
            Err(e) => return throw_error(env, &format!("decode_persistent_state failed: {}", e)),
        };

        let ctx_out = encode_static_context(&ctx);
        let state_out = encode_persistent_state(&state);
        let state_hash = state.canonical_hash(&ctx);
        let hash_hex = format!("{:016x}", state_hash);

        let mut obj: napi_value = ptr::null_mut();
        if napi_create_object(env, &mut obj) != NAPI_OK {
            return throw_error(env, "Failed to create result object");
        }

        let js_ctx_buf = match create_js_buffer(env, &ctx_out) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_state_buf = match create_js_buffer(env, &state_out) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_hash = match create_js_string(env, &hash_hex) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_active_count = match create_js_u32(env, ctx.active_count as u32) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };

        let mut js_team_sizes: napi_value = ptr::null_mut();
        if napi_create_array_with_length(env, 2, &mut js_team_sizes) != NAPI_OK {
            return throw_error(env, "Failed to create teamSizes array");
        }
        for (i, side) in ctx.sides.iter().enumerate() {
            let sz = match create_js_u32(env, side.team.len() as u32) {
                Ok(v) => v,
                Err(e) => return throw_error(env, e),
            };
            if napi_set_element(env, js_team_sizes, i as u32, sz) != NAPI_OK {
                return throw_error(env, "Failed to set teamSizes element");
            }
        }

        if let Err(e) = set_prop(env, obj, b"ctxBuf\0", js_ctx_buf)
            .and_then(|_| set_prop(env, obj, b"stateBuf\0", js_state_buf))
            .and_then(|_| set_prop(env, obj, b"stateHashHex\0", js_hash))
            .and_then(|_| set_prop(env, obj, b"activeCount\0", js_active_count))
            .and_then(|_| set_prop(env, obj, b"teamSizes\0", js_team_sizes))
        {
            return throw_error(env, e);
        }

        obj
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in roundTripContextAndState") },
    }
}

/// `checkAdmission(ctxBuf: Uint8Array) -> { supported: boolean, reason: string }`
extern "C" fn js_check_admission(env: napi_env, info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 1;
        let mut argv: [napi_value; 1] = [ptr::null_mut()];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 1 {
            return throw_type_error(env, "checkAdmission requires (ctxBuf: Uint8Array)");
        }

        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => c,
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };

        let report = check_admission(&ctx);
        let mut obj: napi_value = ptr::null_mut();
        if napi_create_object(env, &mut obj) != NAPI_OK {
            return throw_error(env, "Failed to create admission report object");
        }
        let js_supported = match create_js_bool(env, report.supported) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_reason = match create_js_string(env, &report.reason) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        if let Err(e) = set_prop(env, obj, b"supported\0", js_supported)
            .and_then(|_| set_prop(env, obj, b"reason\0", js_reason))
        {
            return throw_error(env, e);
        }
        obj
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in checkAdmission") },
    }
}

/// `solveBoundedNative(ctxBuf, stateBuf, optsBuf) -> Buffer`
extern "C" fn js_solve_bounded_native(env: napi_env, info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 3;
        let mut argv: [napi_value; 3] = [ptr::null_mut(); 3];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 3 {
            return throw_type_error(
                env,
                "solveBoundedNative requires (ctxBuf: Uint8Array, stateBuf: Uint8Array, optsBuf: Uint8Array)",
            );
        }
        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let state_bytes = match extract_u8_slice(env, argv[1]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let opts_bytes = match extract_u8_slice(env, argv[2]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => c,
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };
        let state = match decode_persistent_state(state_bytes) {
            Ok(s) => s,
            Err(e) => return throw_error(env, &format!("decode_persistent_state failed: {}", e)),
        };
        let opts = match decode_solve_options(opts_bytes) {
            Ok(o) => o,
            Err(e) => return throw_error(env, &format!("decode_solve_options failed: {}", e)),
        };
        let report = check_admission(&ctx);
        if !report.supported {
            return throw_error(
                env,
                &format!("Battle not admitted by native solver: {}", report.reason),
            );
        }
        let result = solve_bounded(ctx, state, opts);
        let encoded = encode_solve_result(&result);
        match create_js_buffer(env, &encoded) {
            Ok(b) => b,
            Err(e) => throw_error(env, e),
        }
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in solveBoundedNative") },
    }
}

unsafe fn export_fn(
    env: napi_env,
    exports: napi_value,
    name: &[u8], // null-terminated
    cb: napi_callback,
) -> bool {
    let mut fn_val: napi_value = ptr::null_mut();
    if napi_create_function(
        env,
        name.as_ptr() as *const c_char,
        NAPI_AUTO_LENGTH,
        cb,
        ptr::null_mut(),
        &mut fn_val,
    ) != NAPI_OK
    {
        return false;
    }
    napi_set_named_property(env, exports, name.as_ptr() as *const c_char, fn_val) == NAPI_OK
}

/// `legalActionsNative(ctxBuf, stateBuf, side) -> Buffer`
extern "C" fn js_legal_actions_native(env: napi_env, info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 3;
        let mut argv: [napi_value; 3] = [ptr::null_mut(); 3];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 3 {
            return throw_type_error(env, "legalActionsNative requires (ctxBuf, stateBuf, side)");
        }
        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let state_bytes = match extract_u8_slice(env, argv[1]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let side = match extract_u32(env, argv[2]) {
            Ok(s) if s <= 1 => s as usize,
            _ => return throw_type_error(env, "side must be 0 or 1"),
        };
        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => c,
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };
        let state = match decode_persistent_state(state_bytes) {
            Ok(s) => s,
            Err(e) => return throw_error(env, &format!("decode_persistent_state failed: {}", e)),
        };
        let actions = legal_side_actions(&ctx, &state, side);
        let encoded = encode_side_action_list(&actions);
        match create_js_buffer(env, &encoded) {
            Ok(b) => b,
            Err(e) => throw_error(env, e),
        }
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in legalActionsNative") },
    }
}

/// `stepBattleNative(ctxBuf, stateBuf, a1Buf, a2Buf) -> { outcomes, remainingMass, branchesEvaluated }`
extern "C" fn js_step_battle_native(env: napi_env, info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 4;
        let mut argv: [napi_value; 4] = [ptr::null_mut(); 4];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 4 {
            return throw_type_error(
                env,
                "stepBattleNative requires (ctxBuf, stateBuf, a1Buf, a2Buf)",
            );
        }
        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let state_bytes = match extract_u8_slice(env, argv[1]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let a1_bytes = match extract_u8_slice(env, argv[2]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let a2_bytes = match extract_u8_slice(env, argv[3]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => c,
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };
        let state = match decode_persistent_state(state_bytes) {
            Ok(s) => s,
            Err(e) => return throw_error(env, &format!("decode_persistent_state failed: {}", e)),
        };
        let a1 = match decode_side_action(a1_bytes) {
            Ok(a) => a,
            Err(e) => return throw_error(env, &format!("decode_side_action(p1) failed: {}", e)),
        };
        let a2 = match decode_side_action(a2_bytes) {
            Ok(a) => a,
            Err(e) => return throw_error(env, &format!("decode_side_action(p2) failed: {}", e)),
        };

        let mut scratch = TurnScratch::new();
        let step_res = step_battle(&ctx, &state, &a1, &a2, &mut scratch);

        let mut obj: napi_value = ptr::null_mut();
        if napi_create_object(env, &mut obj) != NAPI_OK {
            return throw_error(env, "Failed to create result object");
        }
        let mut js_outcomes: napi_value = ptr::null_mut();
        if napi_create_array_with_length(env, step_res.outcomes.len(), &mut js_outcomes) != NAPI_OK
        {
            return throw_error(env, "Failed to create outcomes array");
        }
        for (idx, o) in step_res.outcomes.iter().enumerate() {
            let mut item: napi_value = ptr::null_mut();
            if napi_create_object(env, &mut item) != NAPI_OK {
                return throw_error(env, "Failed to create outcome object");
            }
            let js_prob = match create_js_f64(env, o.prob) {
                Ok(v) => v,
                Err(e) => return throw_error(env, e),
            };
            let js_term = match o.terminal {
                Some(t) => match create_js_f64(env, t) {
                    Ok(v) => v,
                    Err(e) => return throw_error(env, e),
                },
                None => match create_js_null(env) {
                    Ok(v) => v,
                    Err(e) => return throw_error(env, e),
                },
            };
            let st_buf = encode_persistent_state(&o.state);
            let js_st = match create_js_buffer(env, &st_buf) {
                Ok(v) => v,
                Err(e) => return throw_error(env, e),
            };
            if let Err(e) = set_prop(env, item, b"prob\0", js_prob)
                .and_then(|_| set_prop(env, item, b"terminal\0", js_term))
                .and_then(|_| set_prop(env, item, b"stateBuf\0", js_st))
            {
                return throw_error(env, e);
            }
            if napi_set_element(env, js_outcomes, idx as u32, item) != NAPI_OK {
                return throw_error(env, "Failed to set outcome element");
            }
        }

        let js_rem = match create_js_f64(env, step_res.remaining_mass) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_eval = match create_js_u32(env, step_res.branches_evaluated) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        if let Err(e) = set_prop(env, obj, b"outcomes\0", js_outcomes)
            .and_then(|_| set_prop(env, obj, b"remainingMass\0", js_rem))
            .and_then(|_| set_prop(env, obj, b"branchesEvaluated\0", js_eval))
        {
            return throw_error(env, e);
        }
        obj
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in stepBattleNative") },
    }
}

/// `benchStepBattleNative(ctxBuf, stateBuf, a1Buf, a2Buf, iterations, threads)`
extern "C" fn js_bench_step_battle_native(env: napi_env, info: napi_callback_info) -> napi_value {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe {
        let mut argc: usize = 6;
        let mut argv: [napi_value; 6] = [ptr::null_mut(); 6];
        if napi_get_cb_info(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        ) != NAPI_OK
        {
            return throw_error(env, "Failed to read callback arguments");
        }
        if argc < 6 {
            return throw_type_error(env, "benchStepBattleNative requires 6 arguments");
        }
        let ctx_bytes = match extract_u8_slice(env, argv[0]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let state_bytes = match extract_u8_slice(env, argv[1]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let a1_bytes = match extract_u8_slice(env, argv[2]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let a2_bytes = match extract_u8_slice(env, argv[3]) {
            Ok(s) => s,
            Err(e) => return throw_type_error(env, e),
        };
        let iterations = match extract_u32(env, argv[4]) {
            Ok(v) if v >= 1 => v as usize,
            _ => return throw_type_error(env, "iterations must be >= 1"),
        };
        let threads = match extract_u32(env, argv[5]) {
            Ok(v) if v >= 1 => (v as usize).min(64),
            _ => return throw_type_error(env, "threads must be >= 1"),
        };
        let ctx = match decode_static_context(ctx_bytes) {
            Ok(c) => Arc::new(c),
            Err(e) => return throw_error(env, &format!("decode_static_context failed: {}", e)),
        };
        let state = match decode_persistent_state(state_bytes) {
            Ok(s) => s,
            Err(e) => return throw_error(env, &format!("decode_persistent_state failed: {}", e)),
        };
        let a1 = match decode_side_action(a1_bytes) {
            Ok(a) => a,
            Err(e) => return throw_error(env, &format!("decode_side_action(p1) failed: {}", e)),
        };
        let a2 = match decode_side_action(a2_bytes) {
            Ok(a) => a,
            Err(e) => return throw_error(env, &format!("decode_side_action(p2) failed: {}", e)),
        };

        let start = Instant::now();
        let outcomes_count: usize = if threads <= 1 {
            let mut scratch = TurnScratch::new();
            let mut count = 0usize;
            for _ in 0..iterations {
                let r = step_battle(&ctx, &state, &a1, &a2, &mut scratch);
                count = r.outcomes.len();
            }
            count
        } else {
            let per_thread = iterations / threads;
            let rem = iterations % threads;
            let mut last_count = 0usize;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(threads);
                for t in 0..threads {
                    let iters = per_thread + if t < rem { 1 } else { 0 };
                    let ctx_ref = Arc::clone(&ctx);
                    let st_ref = &state;
                    let a1_ref = &a1;
                    let a2_ref = &a2;
                    handles.push(scope.spawn(move || {
                        let mut scratch = TurnScratch::new();
                        let mut count = 0usize;
                        for _ in 0..iters {
                            let r = step_battle(&ctx_ref, st_ref, a1_ref, a2_ref, &mut scratch);
                            count = r.outcomes.len();
                        }
                        count
                    }));
                }
                for h in handles {
                    if let Ok(c) = h.join() {
                        last_count = c;
                    }
                }
            });
            last_count
        };
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

        let mut obj: napi_value = ptr::null_mut();
        if napi_create_object(env, &mut obj) != NAPI_OK {
            return throw_error(env, "Failed to create bench result object");
        }
        let js_elapsed = match create_js_f64(env, elapsed_ms) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_calls = match create_js_u32(env, iterations as u32) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        let js_outs = match create_js_u32(env, outcomes_count as u32) {
            Ok(v) => v,
            Err(e) => return throw_error(env, e),
        };
        if let Err(e) = set_prop(env, obj, b"elapsedMs\0", js_elapsed)
            .and_then(|_| set_prop(env, obj, b"totalCalls\0", js_calls))
            .and_then(|_| set_prop(env, obj, b"outcomesCount\0", js_outs))
        {
            return throw_error(env, e);
        }
        obj
    }));
    match res {
        Ok(val) => val,
        Err(_) => unsafe { throw_error(env, "Panic in benchStepBattleNative") },
    }
}

/// Node-API module entrypoint.
///
/// # Safety
/// Must only be invoked by the Node.js runtime with valid `napi_env` and `exports` handles.
#[no_mangle]
pub unsafe extern "C" fn napi_register_module_v1(env: napi_env, exports: napi_value) -> napi_value {
    unsafe {
        if !export_fn(env, exports, b"nativeEngineInfo\0", js_native_engine_info) {
            return throw_error(env, "Failed to export nativeEngineInfo");
        }
        if !export_fn(
            env,
            exports,
            b"roundTripContextAndState\0",
            js_round_trip_context_and_state,
        ) {
            return throw_error(env, "Failed to export roundTripContextAndState");
        }
        if !export_fn(env, exports, b"checkAdmission\0", js_check_admission) {
            return throw_error(env, "Failed to export checkAdmission");
        }
        if !export_fn(
            env,
            exports,
            b"legalActionsNative\0",
            js_legal_actions_native,
        ) {
            return throw_error(env, "Failed to export legalActionsNative");
        }
        if !export_fn(env, exports, b"stepBattleNative\0", js_step_battle_native) {
            return throw_error(env, "Failed to export stepBattleNative");
        }
        if !export_fn(
            env,
            exports,
            b"benchStepBattleNative\0",
            js_bench_step_battle_native,
        ) {
            return throw_error(env, "Failed to export benchStepBattleNative");
        }
        if !export_fn(
            env,
            exports,
            b"solveBoundedNative\0",
            js_solve_bounded_native,
        ) {
            return throw_error(env, "Failed to export solveBoundedNative");
        }
        exports
    }
}
