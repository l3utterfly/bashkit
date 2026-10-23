use bashkit_capi::*;
use std::ffi::c_void;
use std::ptr;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

fn bytes(value: &[u8]) -> BashkitBytes {
    BashkitBytes {
        ptr: value.as_ptr(),
        len: value.len(),
    }
}
unsafe fn copy(value: BashkitBytes) -> Vec<u8> {
    if value.len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(value.ptr, value.len).to_vec() }
    }
}

#[derive(Default)]
struct Host {
    workers: Mutex<Vec<JoinHandle<()>>>,
    bash: std::sync::atomic::AtomicUsize,
    reentry: std::sync::atomic::AtomicU32,
}
unsafe extern "C" fn handler(data: *mut c_void, call: *mut BashkitCommandCall) {
    let host = unsafe { &*(data as *const Host) };
    let address = call as usize;
    host.workers
        .lock()
        .unwrap()
        .push(thread::spawn(move || unsafe {
            let call = address as *mut BashkitCommandCall;
            let arg = copy(bashkit_command_call_arg(call, 0));
            let input = copy(bashkit_command_call_field(call, 3));
            let out = if arg == b"large" {
                vec![b'x'; 1024 * 1024]
            } else {
                input
            };
            assert_eq!(
                bashkit_command_call_complete(call, 7, bytes(&out), bytes(b"err\0")),
                BashkitStatus::Ok
            );
            assert_eq!(
                bashkit_command_call_complete(call, 0, bytes(b""), bytes(b"")),
                BashkitStatus::InvalidArgument
            );
            bashkit_command_call_free(call);
        }));
}

#[test]
fn binary_finite_pipeline_and_exit_status() {
    unsafe {
        let host = Host::default();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(bashkit_create_with_command_handler_v1(bytes(br#"{"schema_version":1,"host_commands":["python","python3"],"limits":{"max_output_bytes":2000000}}"#),
        Some(handler), &host as *const _ as *mut _, &mut bash, &mut error), BashkitStatus::Ok);
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(
                bash,
                bytes(b"python large | python3"),
                &mut result,
                &mut error
            ),
            BashkitStatus::Ok
        );
        assert_eq!(copy(bashkit_result_stdout(result)), vec![b'x'; 1024 * 1024]);
        assert_eq!(copy(bashkit_result_stderr(result)), b"err\0err\0");
        assert_eq!(bashkit_result_exit_code(result), 7);
        bashkit_result_free(result);
        for worker in host.workers.lock().unwrap().drain(..) {
            worker.join().unwrap();
        }
        bashkit_free(bash);
    }
}

unsafe extern "C" fn cancelled_handler(data: *mut c_void, call: *mut BashkitCommandCall) {
    let host = unsafe { &*(data as *const Host) };
    // Reentry must fail before creating a nested runtime or taking a lock.
    unsafe {
        let bash = host.bash.load(std::sync::atomic::Ordering::Relaxed) as *mut Bashkit;
        let mut result = ptr::null_mut();
        let mut error = ptr::null_mut();
        host.reentry.store(
            bashkit_execute(bash, bytes(b"true"), &mut result, &mut error) as u32,
            std::sync::atomic::Ordering::Relaxed,
        );
        bashkit_error_free(error);
    }
    let address = call as usize;
    host.workers
        .lock()
        .unwrap()
        .push(thread::spawn(move || unsafe {
            let call = address as *mut BashkitCommandCall;
            while bashkit_command_call_cancelled(call) == 0 {
                thread::sleep(std::time::Duration::from_millis(2));
            }
            assert_eq!(
                bashkit_command_call_complete(call, 0, bytes(b"late"), bytes(b"")),
                BashkitStatus::Cancelled
            );
            bashkit_command_call_free(call);
        }));
}

#[test]
fn deadline_revokes_owned_calls() {
    unsafe {
        let host = Host::default();
        let mut bash = ptr::null_mut();
        let mut error = ptr::null_mut();
        assert_eq!(bashkit_create_with_command_handler_v1(bytes(br#"{"schema_version":1,"host_commands":["python"],"limits":{"timeout_ms":30}}"#),
        Some(cancelled_handler), &host as *const _ as *mut _, &mut bash, &mut error), BashkitStatus::Ok);
        host.bash
            .store(bash as usize, std::sync::atomic::Ordering::Relaxed);
        let mut result = ptr::null_mut();
        assert_eq!(
            bashkit_execute(bash, bytes(b"python"), &mut result, &mut error),
            BashkitStatus::ExecutionError
        );
        bashkit_error_free(error);
        assert_eq!(
            host.reentry.load(std::sync::atomic::Ordering::Relaxed),
            BashkitStatus::Busy as u32
        );
        for worker in host.workers.lock().unwrap().drain(..) {
            worker.join().unwrap();
        }
        bashkit_free(bash);
    }
}
