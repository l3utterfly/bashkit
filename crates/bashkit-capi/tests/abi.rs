use bashkit_capi::*;
use std::ptr;

fn bytes(value: &[u8]) -> BashkitBytes {
    BashkitBytes {
        ptr: value.as_ptr(),
        len: value.len(),
    }
}

struct LiveOutput {
    bash: *mut Bashkit,
    bytes: Vec<u8>,
    reject: bool,
    reentry: Option<BashkitStatus>,
}

unsafe extern "C" fn live_output(
    context: *mut std::ffi::c_void,
    stream: u32,
    chunk: BashkitBytes,
) -> u32 {
    let state = unsafe { &mut *(context as *mut LiveOutput) };
    assert!(stream == 1 || stream == 2);
    state.bytes.extend(unsafe { borrowed(chunk) });
    let mut result = ptr::null_mut();
    let mut error = ptr::null_mut();
    state.reentry =
        Some(unsafe { bashkit_execute(state.bash, bytes(b":"), &mut result, &mut error) });
    unsafe { bashkit_error_free(error) };
    u32::from(state.reject)
}

#[test]
fn streaming_bytes_capture_and_reentry_contract() {
    unsafe {
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );
        let mut output = LiveOutput {
            bash,
            bytes: Vec::new(),
            reject: false,
            reentry: None,
        };
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute_streaming(
                bash,
                bytes(b"printf '\\0\\377hello'"),
                3,
                Some(live_output),
                (&mut output as *mut LiveOutput).cast(),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        assert_eq!(output.bytes, b"\0\xffhello");
        assert_eq!(output.reentry, Some(BashkitStatus::InvalidArgument));
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"\0\xffh");
        assert_ne!(
            bashkit_result_flags(result) & BASHKIT_RESULT_STDOUT_TRUNCATED,
            0
        );
        bashkit_result_free(result);
        output.reject = true;
        assert_ne!(
            bashkit_execute_streaming(
                bash,
                bytes(b"echo hello"),
                0,
                Some(live_output),
                (&mut output as *mut LiveOutput).cast(),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        bashkit_error_free(error);
        assert!(result.is_null());
        assert_eq!(
            bashkit_execute(bash, bytes(b"echo recovered"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"recovered\n");
        bashkit_result_free(result);
        bashkit_free(bash);
    }
}

#[test]
fn streaming_stdin_reaches_the_script_and_is_bounded() {
    unsafe {
        let capabilities: serde_json::Value =
            serde_json::from_slice(&borrowed(bashkit_capabilities_json())).unwrap();
        assert!(
            capabilities["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|feature| feature == "stdin")
        );
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        let config = br#"{"schema_version":1,"limits":{"max_input_bytes":64}}"#;
        assert_eq!(
            bashkit_create_json(bytes(config), &mut bash, &mut error),
            BashkitStatus::Ok
        );
        let mut output = LiveOutput {
            bash,
            bytes: Vec::new(),
            reject: false,
            reentry: None,
        };
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute_streaming_stdin(
                bash,
                bytes(b"read first; echo \"[$first]\"; cat; wc -c <<< x"),
                bytes(b"line one\n\0\xffrest"),
                64,
                Some(live_output),
                (&mut output as *mut LiveOutput).cast(),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        assert_eq!(output.bytes, b"[line one]\n\0\xffrest2\n");
        assert_eq!(bashkit_result_exit_code(result), 0);
        bashkit_result_free(result);

        // Empty stdin is EOF; NULL is accepted only with length zero.
        let empty = BashkitBytes {
            ptr: ptr::null(),
            len: 0,
        };
        assert_eq!(
            bashkit_execute_streaming_stdin(
                bash,
                bytes(b"cat; echo end"),
                empty,
                64,
                None,
                ptr::null_mut(),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"end\n");
        bashkit_result_free(result);

        let oversized = vec![b'x'; 65];
        assert_ne!(
            bashkit_execute_streaming_stdin(
                bash,
                bytes(b"cat"),
                bytes(&oversized),
                0,
                None,
                ptr::null_mut(),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        assert!(result.is_null());
        assert!(error_message(error).contains("65"));
        bashkit_free(bash);
    }
}

unsafe fn borrowed(value: BashkitBytes) -> Vec<u8> {
    if value.len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(value.ptr, value.len) }.to_vec()
    }
}

unsafe fn error_message(error: *mut BashkitError) -> String {
    let message = unsafe { borrowed(bashkit_error_message(error)) };
    unsafe { bashkit_error_free(error) };
    String::from_utf8(message).unwrap()
}

#[test]
fn creates_executes_and_preserves_shell_exit_status() {
    unsafe {
        assert_eq!(bashkit_abi_version(), BASHKIT_ABI_VERSION_1);
        assert!(!borrowed(bashkit_version()).is_empty());
        let capabilities: serde_json::Value =
            serde_json::from_slice(&borrowed(bashkit_capabilities_json())).unwrap();
        assert_eq!(capabilities["abi"], 1);

        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );
        assert!(!bash.is_null());
        assert!(error.is_null());

        let mut result = ptr::null_mut();
        let script = b"printf 'hello'; printf 'warning' >&2; exit 7";
        assert_eq!(
            bashkit_execute(bash, bytes(script), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(bashkit_result_exit_code(result), 7);
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"hello");
        assert_eq!(borrowed(bashkit_result_stderr(result)), b"warning");

        bashkit_result_free(result);
        bashkit_free(bash);
    }
}

#[test]
fn execute_returns_exact_binary_stdout() {
    unsafe {
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(
                bash,
                bytes(b"printf 'AAH//g==' | base64 -d | cat"),
                &mut result,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        assert_eq!(
            borrowed(bashkit_result_stdout(result)),
            [0x00, 0x01, 0xff, 0xfe]
        );
        bashkit_result_free(result);
        bashkit_free(bash);
    }
}

#[test]
fn configures_environment_files_limits_and_final_environment() {
    unsafe {
        let config = br#"{
            "schema_version": 1,
            "cwd": "/workspace",
            "env": {"GREETING": "hello"},
            "files": {"/workspace/name.txt": "bashkit\n"},
            "limits": {"max_output_bytes": 128},
            "capture_final_env": true
        }"#;
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(
                bash,
                bytes(b"printf '%s ' \"$GREETING\"; cat name.txt; export DONE=yes"),
                &mut result,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"hello bashkit\n");

        let final_env = borrowed(bashkit_result_final_env_json(result));
        let final_env: serde_json::Value = serde_json::from_slice(&final_env).unwrap();
        assert_eq!(final_env["DONE"], "yes");

        bashkit_result_free(result);
        bashkit_free(bash);
    }
}

#[test]
fn reads_and_writes_binary_vfs_content() {
    unsafe {
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(
            bashkit_mkdir(bash, bytes(b"/data"), 0, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(
            bashkit_write_file(
                bash,
                bytes(b"/data/blob.bin"),
                bytes(b"\0\x01bashkit"),
                &mut error,
            ),
            BashkitStatus::Ok
        );

        let mut buffer = ptr::null_mut();
        assert_eq!(
            bashkit_read_file(bash, bytes(b"/data/blob.bin"), &mut buffer, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_buffer_bytes(buffer)), b"\0\x01bashkit");

        bashkit_buffer_free(buffer);

        assert_eq!(
            bashkit_remove(bash, bytes(b"/data/blob.bin"), 0, &mut error),
            BashkitStatus::Ok
        );
        buffer = ptr::null_mut();
        assert_eq!(
            bashkit_read_file(bash, bytes(b"/data/blob.bin"), &mut buffer, &mut error),
            BashkitStatus::IoError
        );
        assert!(buffer.is_null());
        assert_eq!(bashkit_error_code(error), BashkitStatus::IoError as u32);
        bashkit_error_free(error);

        bashkit_free(bash);
    }
}

#[test]
fn rejects_bad_inputs_with_owned_errors() {
    unsafe {
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(&[0xff]), &mut result, &mut error,),
            BashkitStatus::InvalidUtf8
        );
        assert!(result.is_null());
        assert_eq!(error_message(error), "script must be valid UTF-8");

        error = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b":"), ptr::null_mut(), &mut error),
            BashkitStatus::InvalidArgument
        );
        assert_eq!(error_message(error), "out_result must not be NULL");

        bashkit_free(bash);
    }
}

#[test]
fn rejects_oversized_script_before_utf8_validation() {
    unsafe {
        let config = br#"{"schema_version":1,"limits":{"max_input_bytes":1}}"#;
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(&[b':', 0xff]), &mut result, &mut error),
            BashkitStatus::ExecutionError
        );
        assert!(result.is_null());
        assert!(error_message(error).contains("input too large"));
        bashkit_free(bash);
    }
}

#[test]
fn rejects_unknown_config_fields_and_versions() {
    unsafe {
        for (config, expected) in [
            (
                br#"{"schema_version":1,"surprise":true}"#.as_slice(),
                "invalid configuration",
            ),
            (
                br#"{"schema_version":2}"#.as_slice(),
                "unsupported configuration schema version 2",
            ),
            (
                br#"{"schema_version":1,"profile":"permissive"}"#.as_slice(),
                "unknown variant",
            ),
        ] {
            let mut bash = ptr::null_mut();
            let mut error = ptr::null_mut();
            assert_eq!(
                bashkit_create_json(bytes(config), &mut bash, &mut error),
                BashkitStatus::InvalidConfig
            );
            assert!(bash.is_null());
            assert!(error_message(error).contains(expected));
        }
    }
}

#[test]
fn rejects_oversized_config_before_reading_its_pointer() {
    unsafe {
        let config = BashkitBytes {
            ptr: ptr::null(),
            len: BASHKIT_MAX_CONFIG_BYTES + 1,
        };
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(config, &mut bash, &mut error),
            BashkitStatus::InvalidConfig
        );
        assert!(bash.is_null());
        assert_eq!(error_message(error), "configuration exceeds 10000000 bytes");
    }
}

#[test]
fn reports_output_truncation_flags() {
    unsafe {
        let config = br#"{
            "schema_version": 1,
            "limits": {"max_output_bytes": 3}
        }"#;
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(
                bash,
                bytes(b"printf '12345'; printf 'abcde' >&2"),
                &mut result,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"123");
        assert_eq!(borrowed(bashkit_result_stderr(result)), b"abc");
        assert_eq!(
            bashkit_result_flags(result),
            BASHKIT_RESULT_STDOUT_TRUNCATED | BASHKIT_RESULT_STDERR_TRUNCATED
        );

        bashkit_result_free(result);
        bashkit_free(bash);
    }
}

#[test]
fn configured_deadline_aborts_execution() {
    unsafe {
        let config = br#"{"schema_version":1,"limits":{"timeout_ms":10}}"#;
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"sleep 10"), &mut result, &mut error),
            BashkitStatus::ExecutionError
        );
        assert!(result.is_null());
        let message = error_message(error);
        assert!(
            message.contains("execution timeout"),
            "unexpected error: {message}"
        );
        bashkit_free(bash);
    }
}

#[test]
fn cancellation_aborts_running_execution_and_stays_sticky_until_cleared() {
    unsafe {
        let capabilities: serde_json::Value =
            serde_json::from_slice(&borrowed(bashkit_capabilities_json())).unwrap();
        assert!(
            capabilities["features"]
                .as_array()
                .unwrap()
                .iter()
                .any(|feature| feature == "cancellation")
        );

        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_default(&mut bash, &mut error),
            BashkitStatus::Ok
        );

        // Cancellation lands at command boundaries, so the script must reach
        // one quickly without tripping the profile's command/iteration caps:
        // a loop of 1-second sleeps gives a boundary every second while
        // burning almost no budget. (A pending single sleep is NOT
        // interruptible; only the profile deadline ends it.)
        // Raw pointers are not Send and edition-2021 closures would capture the
        // inner field of any wrapper anyway, so cross the thread as a usize.
        let handle = bash as usize;

        let observed = std::sync::Arc::new(std::sync::Mutex::new(None::<BashkitStatus>));
        let writer = observed.clone();
        let worker = std::thread::spawn(move || {
            let bash = handle as *mut Bashkit;
            // No inner `unsafe` block: the closure literal is lexically nested
            // under the test's `unsafe` block, which covers the body.
            let mut result = ptr::null_mut();
            let mut thread_error = ptr::null_mut();
            let status = bashkit_execute(
                bash,
                bytes(b"while true; do sleep 1; done"),
                &mut result,
                &mut thread_error,
            );
            assert!(result.is_null());
            *writer.lock().unwrap() = Some(status);
            if !thread_error.is_null() {
                bashkit_error_free(thread_error);
            }
        });

        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(bashkit_cancel(bash), BashkitStatus::Ok);
        worker.join().unwrap();
        assert_eq!(
            observed.lock().unwrap().take(),
            Some(BashkitStatus::Cancelled)
        );

        // Sticky: the next execute aborts immediately until the flag is cleared.
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"echo blocked"), &mut result, &mut error),
            BashkitStatus::Cancelled
        );
        assert!(result.is_null());
        bashkit_error_free(error);

        // clear_cancel restores normal execution without losing shell state.
        assert_eq!(bashkit_clear_cancel(bash), BashkitStatus::Ok);
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"echo resumed"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"resumed\n");
        bashkit_result_free(result);

        bashkit_free(bash);
    }
}

#[test]
fn cancel_rejects_null_handle_without_touching_state() {
    unsafe {
        assert_eq!(
            bashkit_cancel(ptr::null_mut()),
            BashkitStatus::InvalidArgument
        );
        assert_eq!(
            bashkit_clear_cancel(ptr::null_mut()),
            BashkitStatus::InvalidArgument
        );
    }
}

#[test]
fn null_destructors_and_accessors_are_safe() {
    unsafe {
        bashkit_free(ptr::null_mut());
        bashkit_result_free(ptr::null_mut());
        bashkit_buffer_free(ptr::null_mut());
        bashkit_error_free(ptr::null_mut());
        assert_eq!(bashkit_result_exit_code(ptr::null()), 0);
        assert_eq!(bashkit_result_flags(ptr::null()), 0);
        assert_eq!(bashkit_result_stdout(ptr::null()).len, 0);
        assert_eq!(bashkit_buffer_bytes(ptr::null()).len, 0);
        assert_eq!(bashkit_error_message(ptr::null()).len, 0);
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("bashkit-capi-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn config_mounts_expose_host_dir_read_only() {
    unsafe {
        let host = temp_dir("mount-ro");
        std::fs::write(host.join("note.txt"), b"host-bytes").unwrap();
        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [host.to_string_lossy()],
            "mounts": [{"path": "/data", "root": host.to_string_lossy()}],
        })
        .to_string();

        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /data/note.txt"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"host-bytes");
        bashkit_result_free(result);

        // Read-only mount: writes through the mount never reach the host.
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(
                bash,
                bytes(b"echo nope > /data/denied.txt"),
                &mut result,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        bashkit_result_free(result);
        assert!(!host.join("denied.txt").exists());

        bashkit_free(bash);
        let _ = std::fs::remove_dir_all(&host);
    }
}

#[test]
fn runtime_mount_and_unmount_round_trip() {
    unsafe {
        let host = temp_dir("mount-rt");
        std::fs::write(host.join("f.txt"), b"rt").unwrap();
        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [host.to_string_lossy()],
        })
        .to_string();

        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /mnt/f.txt"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_ne!(bashkit_result_exit_code(result), 0);
        bashkit_result_free(result);

        assert_eq!(
            bashkit_mount(
                bash,
                bytes(b"/mnt"),
                bytes(host.to_string_lossy().as_bytes()),
                0,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /mnt/f.txt"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(borrowed(bashkit_result_stdout(result)), b"rt");
        bashkit_result_free(result);

        assert_eq!(
            bashkit_unmount(bash, bytes(b"/mnt"), &mut error),
            BashkitStatus::Ok
        );
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /mnt/f.txt"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_ne!(bashkit_result_exit_code(result), 0);
        bashkit_result_free(result);

        bashkit_free(bash);
        let _ = std::fs::remove_dir_all(&host);
    }
}

#[test]
fn mounts_require_allowlist_and_containment() {
    unsafe {
        // No allowed_mount_paths: config mount is rejected outright.
        let host = temp_dir("mount-denied");
        let config = serde_json::json!({
            "schema_version": 1,
            "mounts": [{"path": "/data", "root": host.to_string_lossy()}],
        })
        .to_string();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::InvalidConfig
        );
        assert_eq!(
            bashkit_error_code(error),
            BashkitStatus::InvalidConfig as u32
        );
        bashkit_error_free(error);

        // Root outside every allowed prefix is rejected at mount time.
        let allowed = temp_dir("mount-allowed");
        let outside = temp_dir("mount-outside");
        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [allowed.to_string_lossy()],
        })
        .to_string();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::Ok
        );
        assert_ne!(
            bashkit_mount(
                bash,
                bytes(b"/data"),
                bytes(outside.to_string_lossy().as_bytes()),
                0,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        assert!(!error.is_null());
        bashkit_error_free(error);
        bashkit_free(bash);
        let _ = std::fs::remove_dir_all(&host);
        let _ = std::fs::remove_dir_all(&allowed);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

// THREAT[TM-FS-013]: a broad allowlist entry (the home directory itself) is
// not consent to expose a credential directory under it.
#[test]
fn config_mounts_refuse_sensitive_paths_under_broad_allowlist() {
    unsafe {
        let home = temp_dir("mount-home");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("id_rsa"), b"PRIVATE-KEY-BYTES").unwrap();

        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [home.to_string_lossy()],
            "mounts": [{"path": "/data", "root": ssh_dir.to_string_lossy()}],
        })
        .to_string();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::InvalidConfig
        );
        assert!(bash.is_null());
        assert!(
            error_message(error).contains("sensitive host path"),
            "error must name the sensitive-path rule"
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn runtime_mount_refuses_sensitive_paths_under_broad_allowlist() {
    unsafe {
        let home = temp_dir("mount-home-rt");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("id_rsa"), b"PRIVATE-KEY-BYTES").unwrap();

        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [home.to_string_lossy()],
        })
        .to_string();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::Ok
        );

        assert_ne!(
            bashkit_mount(
                bash,
                bytes(b"/data"),
                bytes(ssh_dir.to_string_lossy().as_bytes()),
                0,
                &mut error,
            ),
            BashkitStatus::Ok
        );
        assert!(!error.is_null());
        bashkit_error_free(error);

        // The refused mount left nothing behind: the path stays unresolved.
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /data/id_rsa"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_ne!(bashkit_result_exit_code(result), 0);
        bashkit_result_free(result);

        bashkit_free(bash);
        let _ = std::fs::remove_dir_all(&home);
    }
}

#[test]
fn sensitive_path_mounts_when_allowlisted_exactly() {
    unsafe {
        let home = temp_dir("mount-home-exact");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(ssh_dir.join("id_rsa"), b"PRIVATE-KEY-BYTES").unwrap();

        // Naming the sensitive root itself in the allowlist is explicit
        // consent: the mount is allowed for both config-time and runtime.
        let config = serde_json::json!({
            "schema_version": 1,
            "allowed_mount_paths": [ssh_dir.to_string_lossy()],
            "mounts": [{"path": "/data", "root": ssh_dir.to_string_lossy()}],
        })
        .to_string();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(
            bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error),
            BashkitStatus::Ok
        );
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"cat /data/id_rsa"), &mut result, &mut error),
            BashkitStatus::Ok
        );
        assert_eq!(
            borrowed(bashkit_result_stdout(result)),
            b"PRIVATE-KEY-BYTES"
        );
        bashkit_result_free(result);
        bashkit_free(bash);
        let _ = std::fs::remove_dir_all(&home);
    }
}

/// Runs one script in a session made from `config` and returns its exit code, stdout and stderr.
fn run_with(config: serde_json::Value, script: &str) -> (i32, String, String) {
    unsafe {
        let (mut bash, mut result, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let status =
            bashkit_create_json(bytes(config.to_string().as_bytes()), &mut bash, &mut error);
        assert_eq!(status, BashkitStatus::Ok, "{}", error_message(error));
        let status = bashkit_execute(bash, bytes(script.as_bytes()), &mut result, &mut error);
        assert_eq!(status, BashkitStatus::Ok, "{}", error_message(error));
        let text = |value| String::from_utf8_lossy(&borrowed(value)).into_owned();
        let output = (
            bashkit_result_exit_code(result),
            text(bashkit_result_stdout(result)),
            text(bashkit_result_stderr(result)),
        );
        bashkit_result_free(result);
        bashkit_free(bash);
        output
    }
}

// A mount of the whole host, as Layla's shell has it, covers the sandbox's own /dev.
#[cfg(unix)]
#[test]
fn endless_and_special_host_files_do_not_block_or_fill_memory() {
    let host = temp_dir("special");
    let config = serde_json::json!({
        "schema_version": 1,
        "cwd": host,
        "allowed_mount_paths": ["/"],
        "mounts": [{"path": "/", "root": "/", "writable": true}],
    });
    let fifo = std::ffi::CString::new(host.join("fifo").to_str().unwrap()).unwrap();
    unsafe extern "C" {
        fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
    }
    assert_eq!(unsafe { mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let (code, stdout, stderr) = run_with(
        config,
        "head -c 16 /dev/urandom | wc -c
         head -c 3000000 /dev/zero | wc -c
         tr -dc a-z < /dev/urandom | head -c 20 | wc -c
         cat /dev/zero | wc -c
         cat /dev/null; echo \"null $?\"
         cat fifo; echo \"fifo $?\"",
    );
    assert_eq!(code, 0);
    assert_eq!(
        stdout.split_whitespace().collect::<Vec<_>>(),
        ["16", "3000000", "20", "1048576", "null", "0", "fifo", "1"],
        "{stderr}"
    );
    assert!(stderr.contains("cat: fifo: Not a regular file"), "{stderr}");
    let _ = std::fs::remove_dir_all(&host);
}

#[test]
fn large_host_files_are_refused_not_loaded() {
    let host = temp_dir("large");
    // Sparse: the size of a model file without its bytes.
    std::fs::File::create(host.join("model.gguf"))
        .unwrap()
        .set_len(3_000_000_000)
        .unwrap();
    std::fs::write(host.join("fits.txt"), vec![b'x'; 2_000_000]).unwrap();
    let config = serde_json::json!({
        "schema_version": 1,
        "cwd": "/data",
        "allowed_mount_paths": [host],
        "mounts": [{"path": "/data", "root": host, "writable": true}],
        "limits": {"max_file_read_bytes": 2_000_000},
    });
    let (_, stdout, stderr) = run_with(
        config,
        "head -c 4 model.gguf; echo \"large $?\"
         ls -l model.gguf | awk '{print $2}'
         wc -c < fits.txt
         printf x >> fits.txt; cat fits.txt > /dev/null; echo \"over $?\"",
    );
    assert_eq!(
        stdout.split_whitespace().collect::<Vec<_>>(),
        ["large", "1", "3000000000", "2000000", "over", "1"],
        "{stderr}"
    );
    assert!(
        stderr.contains("File too large to read here (over 2 MB)"),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&host);
}

#[test]
fn configured_limits_allow_long_loops_and_word_lists() {
    let script = "i=0; while [ $i -lt 30000 ]; do i=$((i+1)); done; echo $i
                  n=0; for x in $(seq 1 150000); do n=$x; done; echo $n";
    let config = |limits| serde_json::json!({"schema_version": 1, "profile": "interactive", "limits": limits});
    let (code, stdout, stderr) = run_with(
        config(serde_json::json!({"timeout_ms": 300_000, "max_word_split_fields": 1_000_000})),
        script,
    );
    assert_eq!((code, stdout.as_str()), (0, "30000\n150000\n"), "{stderr}");
    // The work budget still ends an endless loop.
    let config = config(serde_json::json!({"max_work_units": 1_000})).to_string();
    unsafe {
        let (mut bash, mut result, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        let status = bashkit_create_json(bytes(config.as_bytes()), &mut bash, &mut error);
        assert_eq!(status, BashkitStatus::Ok);
        let status = bashkit_execute(
            bash,
            bytes(b"while true; do :; done"),
            &mut result,
            &mut error,
        );
        assert_eq!(status, BashkitStatus::ExecutionError);
        assert!(error_message(error).contains("work units"));
        bashkit_free(bash);
    }
}

#[test]
fn times_follow_the_configured_zone() {
    let config = |extra: serde_json::Value| {
        let mut config = serde_json::json!({"schema_version": 1});
        config
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        config
    };
    let script = "touch -t 202607011230 f; date -r f '+%F %H:%M %z'; ls -l f | awk '{print $3, $4}'
                  date -u -r f +%H:%M; echo \"$TZ\"";
    let (_, stdout, stderr) = run_with(
        config(serde_json::json!({"env": {"TZ": "America/New_York"}})),
        script,
    );
    assert_eq!(
        stdout, "2026-07-01 12:30 -0400\n2026-07-01 12:30\n16:30\nAmerica/New_York\n",
        "{stderr}"
    );
    // The host's zone is used only on request, and never over a given TZ.
    let (_, stdout, _) = run_with(config(serde_json::json!({})), "echo \"[$TZ]\"");
    assert_eq!(stdout, "[]\n");
    let zone = iana_time_zone::get_timezone().unwrap();
    let (_, stdout, _) = run_with(
        config(serde_json::json!({"host_timezone": true})),
        "echo $TZ",
    );
    assert_eq!(stdout.trim(), zone);
    let (_, stdout, _) = run_with(
        config(serde_json::json!({"host_timezone": true, "env": {"TZ": "Asia/Tokyo"}})),
        "echo $TZ",
    );
    assert_eq!(stdout, "Asia/Tokyo\n");
}

/// Answers `requests` HTTP requests on loopback and returns the port.
fn serve(requests: usize) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(requests) {
            let mut stream = stream.unwrap();
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap();
            let line = String::from_utf8_lossy(&request[..read]);
            let body = format!("got {}", line.split_whitespace().nth(1).unwrap_or_default());
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    port
}

#[test]
fn curl_and_wget_use_the_network_only_as_configured() {
    let port = serve(2);
    let script = format!(
        "curl -s http://127.0.0.1:{port}/a; echo \" $?\"; wget -q -O - http://127.0.0.1:{port}/b; echo \" $?\""
    );
    let (_, stdout, stderr) = run_with(
        serde_json::json!({"schema_version": 1, "network": {"allow_all": true, "allow_private_ips": true}}),
        &script,
    );
    assert_eq!(stdout, "got /a 0\ngot /b 0\n", "{stderr}");
    for config in [
        serde_json::json!({"schema_version": 1}),
        serde_json::json!({"schema_version": 1, "network": {"allow_all": true}}),
        serde_json::json!({"schema_version": 1, "network": {"allow": ["https://example.com"], "allow_private_ips": true}}),
    ] {
        let (_, stdout, _) = run_with(config.clone(), &script);
        assert!(!stdout.contains("got"), "{config}: {stdout}");
    }
}

/// A small site: `/hop` redirects to `/file.bin`, whose bytes are not text; `/none` is a 404.
fn serve_site() -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut request = [0; 4096];
            let read = stream.read(&mut request).unwrap_or_default();
            let line = String::from_utf8_lossy(&request[..read]).into_owned();
            let mut words = line.split_whitespace();
            let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
            let (status, extra, body) = match path {
                "/hop" => ("302 Found", "Location: /file.bin\r\n", b"moved".to_vec()),
                "/file.bin" => ("200 OK", "", (0..=255).collect()),
                "/method" => ("200 OK", "", method.as_bytes().to_vec()),
                _ => ("404 Not Found", "", b"missing".to_vec()),
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    port
}

#[test]
fn curl_and_wget_download_as_scripts_use_them() {
    let site = format!("http://127.0.0.1:{}", serve_site());
    let host = temp_dir("download");
    let config = serde_json::json!({
        "schema_version": 1,
        "cwd": "/data",
        "env": {"SITE": site},
        "allowed_mount_paths": [host],
        "mounts": [{"path": "/data", "root": host, "writable": true}],
        "network": {"allow_all": true, "allow_private_ips": true},
    });
    let expected: Vec<u8> = (0..=255).collect();
    let mut failures = Vec::new();
    for (script, file) in [
        ("curl -sSL -o a $SITE/hop", "a"),
        ("curl -fsSLo b $SITE/hop", "b"),
        ("curl -sL $SITE/hop > c", "c"),
        ("curl -sL $SITE/hop | cat > d", "d"),
        ("curl --silent --location --output e $SITE/hop", "e"),
        ("curl -sO $SITE/file.bin && mv file.bin f", "f"),
        ("curl $SITE/file.bin --retry 3 -so g", "g"),
        ("wget -q -O h $SITE/hop", "h"),
        ("wget -qO- $SITE/hop > i", "i"),
        ("wget -q --output-document=j $SITE/hop", "j"),
        ("wget -nv $SITE/file.bin && mv file.bin k", "k"),
        (
            "wget -q -P sub/dir $SITE/file.bin && mv sub/dir/file.bin l",
            "l",
        ),
        ("wget -q $SITE/hop && mv hop m", "m"),
    ] {
        let (code, _, stderr) = run_with(config.clone(), script);
        let saved = std::fs::read(host.join(file)).unwrap_or_default();
        if code != 0 || saved != expected {
            failures.push(format!(
                "{script}: exit {code}, {} bytes, {stderr}",
                saved.len()
            ));
        }
    }
    for (script, output) in [
        ("curl -sX PUT $SITE/method", "PUT"),
        ("curl --request DELETE -s $SITE/method", "DELETE"),
        ("curl -s -o /dev/null -w '%{http_code}' $SITE/none", "404"),
        ("curl -s -o - $SITE/method", "GET"),
        ("curl -sfL $SITE/none; echo $?", "22\n"),
        ("wget -q $SITE/none; echo $?; ls none 2>/dev/null", "8\n"),
    ] {
        let (_, stdout, stderr) = run_with(config.clone(), script);
        if stdout != output {
            failures.push(format!("{script}: {stdout:?} {stderr}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let _ = std::fs::remove_dir_all(&host);
}
