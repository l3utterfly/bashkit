// Decision: finite host commands buffer stdin before invoking a foreign runtime
// and route output only after it releases its interpreter lock. Foreign work is
// owned by the host, never blocked on this current-thread Tokio executor.
use super::*;
use async_trait::async_trait;
use bashkit::{Command, CommandContext, CommandStatus};
use tokio::sync::oneshot;

pub const BASHKIT_MAX_COMMAND_BYTES: usize = 64 * 1024 * 1024;
pub type BashkitCommandHandlerV1 = unsafe extern "C" fn(*mut c_void, *mut BashkitCommandCall);

#[derive(Clone, Copy)]
pub(super) struct Registration {
    handler: BashkitCommandHandlerV1,
    user_data: *mut c_void,
}
// SAFETY: the host owns registration through handle lifetime and joins all its
// workers before freeing it. Calls may execute on any host thread.
unsafe impl Send for Registration {}
unsafe impl Sync for Registration {}

struct Reply {
    code: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

pub struct BashkitCommandCall {
    name: String,
    args: Vec<String>,
    cwd: String,
    env: Vec<u8>,
    stdin: Vec<u8>,
    revoked: Arc<AtomicBool>,
    reply: Mutex<Option<oneshot::Sender<Reply>>>,
}

struct Revoke(Arc<AtomicBool>);
impl Drop for Revoke {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub(super) struct BufferedCommand(pub Registration);
#[async_trait]
impl Command for BufferedCommand {
    async fn execute(&self, ctx: CommandContext<'_>) -> bashkit::Result<CommandStatus> {
        let mut input = Vec::new();
        while let Some(chunk) = ctx.stdin.read_chunk().await? {
            if chunk.len() > BASHKIT_MAX_COMMAND_BYTES - input.len() {
                ctx.stderr
                    .write_all(b"host command stdin exceeds 64 MiB\n")
                    .await?;
                return Ok(CommandStatus::with_code(1));
            }
            input.extend_from_slice(&chunk);
        }
        let revoked = Arc::new(AtomicBool::new(false));
        let _revoke = Revoke(revoked.clone());
        let (sender, receiver) = oneshot::channel();
        let call = Box::new(BashkitCommandCall {
            name: ctx.name.to_owned(),
            args: ctx.args.to_vec(),
            cwd: ctx.cwd.to_string_lossy().into_owned(),
            env: serde_json::to_vec(ctx.env).map_err(|e| std::io::Error::other(e.to_string()))?,
            stdin: input,
            revoked,
            reply: Mutex::new(Some(sender)),
        });
        {
            let _scope = runtime_functions::enter_callback();
            // SAFETY: ownership transfers once; registration has the C contract.
            unsafe {
                (self.0.handler)(self.0.user_data, Box::into_raw(call));
            }
        }
        match receiver.await {
            Ok(reply) => {
                ctx.stdout.write_all(&reply.stdout).await?;
                ctx.stderr.write_all(&reply.stderr).await?;
                Ok(CommandStatus::with_code(reply.code))
            }
            Err(_) => {
                ctx.stderr
                    .write_all(b"host command released without a response\n")
                    .await?;
                Ok(CommandStatus::with_code(1))
            }
        }
    }
}

/// Construct with explicit host_commands and a finite command dispatcher.
/// # Safety
/// Same pointer/lifetime rules as create_with_runtime_handler_v1. The handler
/// owns every call and must return promptly, never unwind or block this thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_create_with_command_handler_v1(
    config: BashkitBytes,
    handler: Option<BashkitCommandHandlerV1>,
    user_data: *mut c_void,
    out_bash: *mut *mut Bashkit,
    out_error: *mut *mut BashkitError,
) -> BashkitStatus {
    unsafe {
        let Some(handler) = handler else {
            return ffi_boundary(out_error, || {
                let _ = output_slot(out_bash, "out_bash")?;
                Err(ApiFailure::invalid_argument("handler must not be NULL"))
            });
        };
        create_json(
            config,
            None,
            Some(Registration { handler, user_data }),
            out_bash,
            out_error,
        )
    }
}

/// Borrow one field: 0=name, 1=cwd, 2=environment JSON, 3=binary stdin.
/// # Safety
/// call must be null or live; view valid until call_free, which must not race.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_field(
    call: *const BashkitCommandCall,
    field: u32,
) -> BashkitBytes {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some(call) = call.as_ref() else {
            return BashkitBytes::EMPTY;
        };
        BashkitBytes::borrowed(match field {
            0 => call.name.as_bytes(),
            1 => call.cwd.as_bytes(),
            2 => &call.env,
            3 => &call.stdin,
            _ => &[],
        })
    }))
    .unwrap_or(BashkitBytes::EMPTY)
}

/// # Safety
/// call must be null or live, not racing call_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_argc(call: *const BashkitCommandCall) -> usize {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        call.as_ref().map_or(0, |c| c.args.len())
    }))
    .unwrap_or(0)
}

/// # Safety
/// call must be null or live; borrowed bytes live until call_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_arg(
    call: *const BashkitCommandCall,
    index: usize,
) -> BashkitBytes {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        call.as_ref()
            .and_then(|c| c.args.get(index))
            .map_or(BashkitBytes::EMPTY, |s| {
                BashkitBytes::borrowed(s.as_bytes())
            })
    }))
    .unwrap_or(BashkitBytes::EMPTY)
}

/// # Safety
/// call must be null or live, not racing call_free. Revocation includes a dropped
/// invocation (timeout, cancellation, pipeline failure); late replies are rejected.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_cancelled(call: *const BashkitCommandCall) -> u32 {
    catch_unwind(AssertUnwindSafe(|| unsafe {
        u32::from(
            call.as_ref()
                .is_none_or(|c| c.revoked.load(Ordering::Acquire)),
        )
    }))
    .unwrap_or(1)
}

/// Copy binary output and complete once. Invalid/oversized buffers leave the call
/// unanswered. Nonzero exit codes are normal completion, not ABI errors.
/// # Safety
/// call live, bytes readable; neither may race destruction.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_complete(
    call: *mut BashkitCommandCall,
    code: i32,
    stdout: BashkitBytes,
    stderr: BashkitBytes,
) -> BashkitStatus {
    unsafe {
        ffi_boundary(ptr::null_mut(), || {
            let call = call
                .as_ref()
                .ok_or_else(|| ApiFailure::invalid_argument("call is NULL"))?;
            if call.revoked.load(Ordering::Acquire) {
                return Err(ApiFailure::new(
                    BashkitStatus::Cancelled,
                    "command is no longer active",
                ));
            }
            if stdout.len > BASHKIT_MAX_COMMAND_BYTES || stderr.len > BASHKIT_MAX_COMMAND_BYTES {
                return Err(ApiFailure::invalid_argument(
                    "command output exceeds 64 MiB",
                ));
            }
            let reply = Reply {
                code,
                stdout: input_bytes(stdout, "stdout")?.to_vec(),
                stderr: input_bytes(stderr, "stderr")?.to_vec(),
            };
            let sender = call
                .reply
                .lock()
                .map_err(|_| ApiFailure::invalid_argument("command reply unavailable"))?
                .take()
                .ok_or_else(|| ApiFailure::invalid_argument("command already answered"))?;
            sender.send(reply).map_err(|_| {
                ApiFailure::new(BashkitStatus::Cancelled, "command is no longer active")
            })
        })
    }
}

/// # Safety
/// call null or library-owned, freed exactly once with no concurrent use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bashkit_command_call_free(call: *mut BashkitCommandCall) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !call.is_null() {
            unsafe {
                drop(Box::from_raw(call));
            }
        }
    }));
}
