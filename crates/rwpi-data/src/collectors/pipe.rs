//! The local message pipe between the RWPI service (`rwpi-service`) and the UI:
//! requests, and short replies (the data itself goes through shared memory,
//! see [`crate::collectors::shm`]).
//!
//! Messages keep their boundaries (`PIPE_TYPE_MESSAGE`), so no framing is
//! needed. Only this machine can connect (`PIPE_REJECT_REMOTE_CLIENTS`, and
//! network logons are denied), and only users logged on at it; the server then
//! decides from each client's token whom it serves ([`Connection::identify`]).
//! Clients may read and write but not create instances, and the server always
//! keeps one instance waiting, so nobody else can serve the name while it runs.
//! Handles are overlapped, so one thread can wait for a message while another
//! sends.

/// The pipe the service serves.
pub const PIPE_NAME: &str = r"\\.\pipe\RWPI-service";

/// Longest message accepted: a peer that is not RWPI cannot make the other end
/// allocate without bound.
pub const MAX_MESSAGE: usize = 256 << 20;

pub use imp::{connect, current_user, ClientIdentity, Connection, Listener, Reader, Writer};

#[cfg(windows)]
mod imp {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::Arc;

    use anyhow::{bail, Context};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        LocalFree, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_MORE_DATA,
        ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
        ERROR_PIPE_NOT_CONNECTED, HANDLE, HLOCAL,
    };
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows::Win32::Security::{
        GetTokenInformation, RevertToSelf, TokenElevation, TokenGroups, TokenUser,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_GROUPS,
        TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE,
        FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_NONE,
        FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE,
    };
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
        GetNamedPipeServerProcessId, ImpersonateNamedPipeClient, SetNamedPipeHandleState,
        WaitNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    };
    use windows::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

    use super::MAX_MESSAGE;

    /// Kernel buffer per direction; a message larger than this waits for the reader.
    const BUFFER: u32 = 256 * 1024;
    /// Read buffer growth step.
    const READ_STEP: usize = 64 * 1024;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn raw(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    /// How an overlapped operation ended.
    enum Done {
        /// Complete, with this many bytes.
        All(u32),
        /// A message longer than the buffer: this many bytes read, more to come.
        More(u32),
        /// The other end is gone (or the operation was cancelled).
        Closed,
    }

    /// One overlapped operation's event; each thread doing I/O has its own.
    struct Event(OwnedHandle);

    impl Event {
        fn new() -> anyhow::Result<Self> {
            // SAFETY: no attributes or name; a new manual-reset event we own.
            let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
                .context("CreateEventW failed")?;
            // SAFETY: a new, valid handle that nothing else owns.
            Ok(Self(unsafe { OwnedHandle::from_raw_handle(event.0) }))
        }

        /// Starts an operation with `start` and waits for it to end.
        fn run(
            &self,
            pipe: HANDLE,
            start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
        ) -> windows::core::Result<Done> {
            let mut overlapped = OVERLAPPED {
                hEvent: raw(&self.0),
                ..Default::default()
            };
            let ended = |e: &windows::core::Error| {
                [
                    ERROR_BROKEN_PIPE,
                    ERROR_PIPE_NOT_CONNECTED,
                    ERROR_NO_DATA,
                    ERROR_OPERATION_ABORTED,
                ]
                .iter()
                .any(|c| e.code() == c.to_hresult())
            };
            match start(&mut overlapped) {
                Ok(()) => {}
                Err(e)
                    if e.code() == ERROR_IO_PENDING.to_hresult()
                        || e.code() == ERROR_MORE_DATA.to_hresult() => {}
                Err(e) if ended(&e) => return Ok(Done::Closed),
                Err(e) => return Err(e),
            }
            let mut bytes = 0;
            // SAFETY: `overlapped` lives on this stack frame until the operation is
            // complete, which this call waits for.
            match unsafe { GetOverlappedResult(pipe, &overlapped, &mut bytes, true) } {
                Ok(()) => Ok(Done::All(bytes)),
                Err(e) if e.code() == ERROR_MORE_DATA.to_hresult() => Ok(Done::More(bytes)),
                Err(e) if ended(&e) => Ok(Done::Closed),
                Err(e) => Err(e),
            }
        }
    }

    /// Receiving end of a connection.
    pub struct Reader {
        pipe: Arc<OwnedHandle>,
        event: Event,
        buffer: Vec<u8>,
    }

    impl Reader {
        fn new(pipe: Arc<OwnedHandle>) -> anyhow::Result<Self> {
            Ok(Self {
                pipe,
                event: Event::new()?,
                buffer: Vec::new(),
            })
        }

        /// Waits for the next message; `None` once the other end has closed.
        pub fn read(&mut self) -> anyhow::Result<Option<&[u8]>> {
            let pipe = raw(&self.pipe);
            let mut len = 0;
            loop {
                if self.buffer.len() < len + READ_STEP {
                    self.buffer.resize(len + READ_STEP, 0);
                }
                let free = &mut self.buffer[len..];
                // SAFETY: `free` and the OVERLAPPED stay valid until `run` has
                // waited for the read to complete.
                let done = self.event.run(pipe, |overlapped| unsafe {
                    ReadFile(pipe, Some(free), None, Some(overlapped))
                });
                match done.context("reading from the pipe failed")? {
                    Done::All(n) => {
                        len += n as usize;
                        return Ok(Some(&self.buffer[..len]));
                    }
                    Done::More(n) => {
                        len += n as usize;
                        if len > MAX_MESSAGE {
                            bail!("message longer than {MAX_MESSAGE} bytes");
                        }
                    }
                    Done::Closed => return Ok(None),
                }
            }
        }
    }

    /// Sending end of a connection.
    pub struct Writer {
        pipe: Arc<OwnedHandle>,
        event: Event,
    }

    impl Writer {
        fn new(pipe: Arc<OwnedHandle>) -> anyhow::Result<Self> {
            Ok(Self {
                pipe,
                event: Event::new()?,
            })
        }

        /// Sends one message; waits while the pipe's buffer is full. Fails once
        /// the other end has closed.
        pub fn write(&mut self, message: &[u8]) -> anyhow::Result<()> {
            let pipe = raw(&self.pipe);
            // SAFETY: `message` and the OVERLAPPED stay valid until `run` has waited
            // for the write to complete.
            let done = self.event.run(pipe, |overlapped| unsafe {
                WriteFile(pipe, Some(message), None, Some(overlapped))
            });
            match done.context("writing to the pipe failed")? {
                Done::All(n) if n as usize == message.len() => Ok(()),
                Done::All(n) | Done::More(n) => bail!("pipe took {n} of {} bytes", message.len()),
                Done::Closed => bail!("the other end closed the pipe"),
            }
        }
    }

    /// Who a client is, from its token.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClientIdentity {
        pub pid: u32,
        /// Its user, as a SID string ("S-1-5-21-…").
        pub user: String,
        /// A member of Administrators, elevated or not (an unelevated token has
        /// the group as deny-only).
        pub administrator: bool,
        /// Running elevated (`TokenElevation`).
        pub elevated: bool,
    }

    /// A connected client. Dropping its reader and writer closes the pipe
    /// instance, which disconnects it.
    pub struct Connection {
        pub reader: Reader,
        pub writer: Writer,
        pipe: Arc<OwnedHandle>,
        pub pid: u32,
    }

    impl Connection {
        /// Who the client is. Windows lets the server read the client's token
        /// only after reading a message from it: call this after the first one.
        pub fn identify(&self) -> anyhow::Result<ClientIdentity> {
            // SAFETY: the pipe is connected and a message was read from it; the
            // thread reverts to itself below, whatever happens in between.
            unsafe { ImpersonateNamedPipeClient(raw(&self.pipe)) }
                .context("ImpersonateNamedPipeClient failed")?;
            let mut token = HANDLE::default();
            // SAFETY: a pseudo-handle and a valid out-pointer; `true`: checked
            // against this process's rights, not the client's.
            let opened =
                unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token) };
            // SAFETY: reverts the impersonation started above.
            let reverted = unsafe { RevertToSelf() };
            if reverted.is_err() {
                // Running on as the client would be worse than stopping.
                panic!("cannot stop impersonating a pipe client");
            }
            opened.context("OpenThreadToken failed")?;
            // SAFETY: opened above, owned from here on.
            let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
            Ok(ClientIdentity {
                pid: self.pid,
                user: token_user(&token)?,
                administrator: token_groups(&token)?
                    .iter()
                    .any(|sid| sid == ADMINISTRATORS),
                elevated: token_elevated(&token)?,
            })
        }
    }

    /// The server end. There is always one instance waiting for the next
    /// client, so the name stays ours while the server runs.
    pub struct Listener {
        name: Vec<u16>,
        waiting: OwnedHandle,
        event: Event,
    }

    impl Listener {
        /// Creates the pipe; fails if it exists already (another server runs).
        pub fn create(name: &str) -> anyhow::Result<Self> {
            let name = wide(name);
            let waiting = instance(&name, true)
                .context("CreateNamedPipeW failed (is the service running already?)")?;
            Ok(Self {
                name,
                waiting,
                event: Event::new()?,
            })
        }

        /// Waits for a client to connect; `None` if it left at once. A new
        /// instance waits for the next client before this returns.
        pub fn accept(&mut self) -> anyhow::Result<Option<Connection>> {
            let pipe = raw(&self.waiting);
            // SAFETY: the OVERLAPPED stays valid until `run` has waited for the
            // connection.
            let done = self.event.run(pipe, |overlapped| unsafe {
                ConnectNamedPipe(pipe, Some(overlapped))
            });
            let connected = match done {
                Ok(Done::All(_)) => true,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                // A client that connected and left before this call.
                Ok(Done::Closed) | Ok(Done::More(_)) => false,
                Err(e) => return Err(e).context("ConnectNamedPipe failed"),
            };
            let next = instance(&self.name, false).context("CreateNamedPipeW failed")?;
            let pipe = Arc::new(std::mem::replace(&mut self.waiting, next));
            if !connected {
                return Ok(None);
            }
            let mut pid = 0;
            // SAFETY: `pipe` is connected; `pid` is a valid out-pointer.
            let _ = unsafe { GetNamedPipeClientProcessId(raw(&pipe), &mut pid) };
            Ok(Some(Connection {
                reader: Reader::new(pipe.clone())?,
                writer: Writer::new(pipe.clone())?,
                pipe,
                pid,
            }))
        }
    }

    /// One instance of the pipe; `first` fails if the name exists.
    fn instance(name: &[u16], first: bool) -> anyhow::Result<OwnedHandle> {
        let sddl = wide(SECURITY_DESCRIPTOR);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` receives a LocalAlloc'ed
        // descriptor, freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .context("invalid pipe security descriptor")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let first = if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(0)
        };
        // SAFETY: `name` is NUL-terminated and `attributes` points to a valid
        // descriptor; both outlive the call.
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(name.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | first,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                Some(&attributes),
            )
        };
        let error = windows::core::Error::from_win32();
        // SAFETY: allocated by the conversion above, not used after this.
        unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        if pipe.is_invalid() {
            return Err(error.into());
        }
        // SAFETY: a new, valid handle that nothing else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(pipe.0) })
    }

    /// The pipe's security descriptor: SYSTEM, administrators and the pipe's
    /// owner (whoever created it: SYSTEM for the service) may do anything; users logged on at this machine (interactive) may connect,
    /// read and write, but not create instances (`FILE_CREATE_PIPE_INSTANCE`,
    /// which `GENERIC_WRITE` would include), so nobody can serve the name;
    /// network logons are denied. Which interactive users are served is decided
    /// from each client's token ([`Connection::identify`]). The medium integrity
    /// label lets unelevated programs write to a pipe an elevated process or a
    /// service created.
    ///
    /// Client rights: FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES |
    /// FILE_WRITE_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE.
    const SECURITY_DESCRIPTOR: &str =
        "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x120183;;;IU)S:(ML;;NW;;;ME)";

    /// Well-known SID of the Administrators group.
    const ADMINISTRATORS: &str = "S-1-5-32-544";

    /// `sid` as a string ("S-1-5-21-…").
    fn sid_string(sid: PSID) -> anyhow::Result<String> {
        let mut text = PWSTR::null();
        // SAFETY: `sid` is a valid SID for the call; `text` receives a
        // LocalAlloc'ed string, freed below.
        unsafe { ConvertSidToStringSidW(sid, &mut text) }
            .context("ConvertSidToStringSidW failed")?;
        // SAFETY: a NUL-terminated string from the call above.
        let string = unsafe { text.to_string() };
        // SAFETY: allocated by ConvertSidToStringSidW, not used after this.
        unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
        Ok(string?)
    }

    /// Token information of class `class`, in a buffer aligned for it.
    fn token_information(
        token: &OwnedHandle,
        class: TOKEN_INFORMATION_CLASS,
    ) -> anyhow::Result<Vec<u64>> {
        let mut len = 0u32;
        // SAFETY: asks only for the size; `len` is a valid out-pointer.
        let _ = unsafe { GetTokenInformation(raw(token), class, None, 0, &mut len) };
        let mut buffer = vec![0u64; (len as usize).div_ceil(size_of::<u64>()).max(1)];
        // SAFETY: the buffer is writable for the size passed.
        unsafe {
            GetTokenInformation(
                raw(token),
                class,
                Some(buffer.as_mut_ptr().cast()),
                (buffer.len() * size_of::<u64>()) as u32,
                &mut len,
            )
        }
        .context("GetTokenInformation failed")?;
        Ok(buffer)
    }

    /// The token's user, as a SID string.
    fn token_user(token: &OwnedHandle) -> anyhow::Result<String> {
        let buffer = token_information(token, TokenUser)?;
        // SAFETY: filled by GetTokenInformation with a TOKEN_USER at its start,
        // aligned for it; its SID points into the buffer, alive for the call.
        let user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        sid_string(user.User.Sid)
    }

    /// The token's groups, enabled or deny-only, as SID strings.
    fn token_groups(token: &OwnedHandle) -> anyhow::Result<Vec<String>> {
        let buffer = token_information(token, TokenGroups)?;
        // SAFETY: filled by GetTokenInformation with a TOKEN_GROUPS at its start,
        // aligned for it, followed by its `GroupCount` entries.
        let groups = unsafe {
            let groups = &*buffer.as_ptr().cast::<TOKEN_GROUPS>();
            std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize)
        };
        groups.iter().map(|group| sid_string(group.Sid)).collect()
    }

    /// Whether the token is elevated.
    fn token_elevated(token: &OwnedHandle) -> anyhow::Result<bool> {
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        // SAFETY: `elevation` is writable for the size passed, which must be
        // exactly its own (a larger buffer is refused for this class).
        unsafe {
            GetTokenInformation(
                raw(token),
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        }
        .context("GetTokenInformation(TokenElevation) failed")?;
        Ok(elevation.TokenIsElevated != 0)
    }

    /// The current process's user, as a SID string.
    pub fn current_user() -> anyhow::Result<String> {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid
        // out-pointer.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .context("OpenProcessToken failed")?;
        // SAFETY: opened above, owned from here on.
        let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
        token_user(&token)
    }

    /// Connects to the server's pipe; `None` when no server runs. Returns the
    /// ends and the server's process ID.
    pub fn connect(name: &str) -> anyhow::Result<Option<(Reader, Writer, u32)>> {
        /// How long to wait for a free instance: the server puts up the next one
        /// right after a client connects.
        const BUSY_WAIT_MS: u32 = 2000;
        let name = wide(name);
        let mut attempts = 0;
        let pipe = loop {
            // SAFETY: `name` is NUL-terminated and outlives the call.
            // Identification level: the server may learn who connected but not
            // act as this user.
            let pipe = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    (FILE_READ_DATA
                        | FILE_WRITE_DATA
                        | FILE_READ_ATTRIBUTES
                        | FILE_WRITE_ATTRIBUTES
                        | SYNCHRONIZE)
                        .0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            match pipe {
                Ok(pipe) => break pipe,
                Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Ok(None),
                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() && attempts < 3 => {
                    attempts += 1;
                    // SAFETY: `name` is NUL-terminated and outlives the call. Its
                    // result only says whether an instance freed up in time;
                    // the next attempt finds out either way.
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), BUSY_WAIT_MS) };
                }
                Err(e) => return Err(e).context("cannot connect to the service's pipe"),
            }
        };
        // SAFETY: a new, valid handle that nothing else owns.
        let pipe = unsafe { OwnedHandle::from_raw_handle(pipe.0) };
        let mode = PIPE_READMODE_MESSAGE;
        // SAFETY: `pipe` is a connected pipe client; `mode` outlives the call.
        unsafe { SetNamedPipeHandleState(raw(&pipe), Some(&mode), None, None) }
            .context("SetNamedPipeHandleState failed")?;
        let mut pid = 0;
        // SAFETY: `pipe` is connected; `pid` is a valid out-pointer.
        let _ = unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut pid) };
        let pipe = Arc::new(pipe);
        Ok(Some((Reader::new(pipe.clone())?, Writer::new(pipe)?, pid)))
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Reader;
    pub struct Writer;
    pub struct Listener;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ClientIdentity {
        pub pid: u32,
        pub user: String,
        pub administrator: bool,
        pub elevated: bool,
    }

    pub struct Connection {
        pub reader: Reader,
        pub writer: Writer,
        pub pid: u32,
    }

    impl Connection {
        pub fn identify(&self) -> anyhow::Result<ClientIdentity> {
            anyhow::bail!("not supported on this platform")
        }
    }

    impl Reader {
        pub fn read(&mut self) -> anyhow::Result<Option<&[u8]>> {
            Ok(None)
        }
    }

    impl Writer {
        pub fn write(&mut self, _message: &[u8]) -> anyhow::Result<()> {
            anyhow::bail!("not supported on this platform")
        }
    }

    impl Listener {
        pub fn create(_name: &str) -> anyhow::Result<Self> {
            anyhow::bail!("not supported on this platform")
        }

        pub fn accept(&mut self) -> anyhow::Result<Option<Connection>> {
            anyhow::bail!("not supported on this platform")
        }
    }

    pub fn connect(_name: &str) -> anyhow::Result<Option<(Reader, Writer, u32)>> {
        Ok(None)
    }

    pub fn current_user() -> anyhow::Result<String> {
        anyhow::bail!("not supported on this platform")
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn messages_keep_their_boundaries_and_clients_are_identified() {
        let name = format!(r"\\.\pipe\RWPI-test-{}", std::process::id());
        let mut listener = Listener::create(&name).expect("create the pipe");
        assert!(
            Listener::create(&name).is_err(),
            "a second server cannot take the name"
        );
        let server = std::thread::spawn(move || {
            // Two clients at once, each echoed on its own thread.
            let echoes: Vec<_> = (0..2)
                .map(|_| {
                    let mut connection = listener
                        .accept()
                        .expect("accept")
                        .expect("the client stays");
                    assert_eq!(connection.pid, std::process::id());
                    std::thread::spawn(move || {
                        let mut identified = false;
                        while let Some(message) = connection.reader.read().expect("read") {
                            let message = message.to_vec();
                            if !identified {
                                let client = connection.identify().expect("identify");
                                assert_eq!(client.user, current_user().expect("user"));
                                assert_eq!(
                                    client.elevated,
                                    crate::collectors::elevation::is_elevated()
                                );
                                identified = true;
                            }
                            connection.writer.write(&message).expect("echo");
                        }
                    })
                })
                .collect();
            for echo in echoes {
                echo.join().expect("echo thread");
            }
        });
        let mut clients: Vec<_> = (0..2)
            .map(|_| {
                let (reader, writer, pid) = connect(&name)
                    .expect("connect")
                    .expect("the server is listening");
                assert_eq!(pid, std::process::id());
                (reader, writer)
            })
            .collect();
        // Longer than the read step and the kernel buffer: read in parts.
        let big: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        for message in [&b"one"[..], &big, b"three"] {
            for (reader, writer) in &mut clients {
                writer.write(message).expect("write");
                assert_eq!(reader.read().expect("read"), Some(message));
            }
        }
        drop(clients);
        server.join().expect("server thread");
    }

    #[test]
    fn connecting_without_a_server_finds_none() {
        let name = format!(r"\\.\pipe\RWPI-test-none-{}", std::process::id());
        assert!(connect(&name).expect("no error").is_none());
    }
}
