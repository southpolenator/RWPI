//! The UI's side: [`ServiceClient`] makes the [`Privileged`] calls in the RWPI
//! service. Each call is one request over the pipe and one answer through the
//! shared section, decoded into the `model` types.

use std::collections::HashMap;

use anyhow::{bail, Context};

use super::history::{Background, ChartHistory};
use super::protocol::{
    decode, encode, hello, read_other_version, Answer, Call, Reply, BUILD, VERSION,
};
use crate::collectors::pipe;
use crate::collectors::privileged::{
    Privileged, ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail, ThreadQuery, Trace,
};
use crate::collectors::shm;
use crate::model::attribution::Attribution;
use crate::model::disk::DiskBytes;
use crate::model::gpu::GpuAllocation;
use crate::model::kernel::KernelMemory;
use crate::model::network::Traffic;
use crate::model::power::EnergyEvent;
use crate::model::process_map::ProcessId;

/// The service answered that a call failed: the connection is fine.
#[derive(Debug)]
pub struct CallFailed(pub String);

impl std::fmt::Display for CallFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CallFailed {}

/// The service refused the connection: it does not serve this user (it serves
/// the users recorded when it was installed or updated, and administrators).
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the service refused the connection: {}", self.0)
    }
}

impl std::error::Error for Refused {}

/// The service is another build of RWPI: it speaks protocol `service` (`None`:
/// a build from before the handshake told versions, which hangs up), not this
/// build's. Updating the service from this build fixes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtherVersion {
    pub service: Option<u32>,
}

impl std::fmt::Display for OtherVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.service {
            Some(version) => write!(
                f,
                "the service speaks protocol version {version}, this UI {VERSION}"
            ),
            None => write!(
                f,
                "the service speaks an older protocol version than this UI ({VERSION})"
            ),
        }
    }
}

impl std::error::Error for OtherVersion {}

pub struct ServiceClient {
    reader: pipe::Reader,
    writer: pipe::Writer,
    section: shm::Reader,
    elevated: bool,
    pid: u32,
    /// The service's build ([`BUILD`]).
    build: String,
}

impl ServiceClient {
    /// Own a temporary connection so cancelling never leaves a pending scan
    /// for another request, even when a Windows file query is still blocked.
    pub(crate) fn open_files(
        mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> anyhow::Result<crate::model::open_files::Snapshot> {
        while !cancelled() {
            match self.call(Call::OpenFiles)? {
                Answer::OpenFiles(Some(snapshot)) => return Ok(snapshot),
                Answer::OpenFiles(None) => continue,
                other => return Err(mismatch(other)),
            }
        }
        bail!("scan cancelled")
    }

    pub fn process_history(
        &mut self,
        ids: &[ProcessId],
        application: Option<&str>,
        window: crate::model::process_history::Window,
    ) -> anyhow::Result<Vec<super::history::Recorded<crate::model::process_history::Usage>>> {
        match self.call(Call::ProcessHistory(
            ids.to_vec(),
            application.map(str::to_owned),
            window,
        ))? {
            Answer::ProcessHistory(history) => Ok(history),
            other => Err(mismatch(other)),
        }
    }

    /// Connects to the service at `pipe_name`; `None` when nothing serves it.
    /// With `expect_pid`, the server must be that process (the service as the
    /// service control manager started it): while the service is stopped, any
    /// program could serve the name.
    pub fn connect(pipe_name: &str, expect_pid: Option<u32>) -> anyhow::Result<Option<Self>> {
        let Some((mut reader, mut writer, pid)) = pipe::connect(pipe_name)? else {
            return Ok(None);
        };
        if let Some(expected) = expect_pid {
            anyhow::ensure!(
                pid == expected,
                "the pipe is served by process {pid}, not by the RWPI service ({expected})"
            );
        }
        writer.write(&hello(VERSION))?;
        // Builds from before the fixed handshake cannot read it and hang up.
        let Some(reply) = reader.read().ok().flatten() else {
            return Err(OtherVersion { service: None }.into());
        };
        if let Some(version) = read_other_version(reply) {
            return Err(OtherVersion {
                service: Some(version),
            }
            .into());
        }
        match decode::<Reply>(reply)? {
            Reply::Welcome {
                elevated,
                build,
                section,
                capacity,
            } => Ok(Some(Self {
                reader,
                writer,
                section: shm::Reader::open(section, capacity as usize)?,
                elevated,
                pid,
                build,
            })),
            Reply::Refused { reason } => Err(Refused(reason).into()),
            other => bail!("unexpected reply to the handshake: {other:?}"),
        }
    }

    /// The service's process ID.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The service runs other code than this build ([`BUILD`]): it speaks the same
    /// protocol, so it can be used, but updating it brings this build's changes.
    pub fn other_build(&self) -> bool {
        self.build != BUILD
    }

    /// The charts' history the service keeps (empty while it keeps none).
    pub fn chart_history(&mut self) -> anyhow::Result<ChartHistory> {
        match self.call(Call::ChartHistory)? {
            Answer::History(history) => Ok(*history),
            other => Err(mismatch(other)),
        }
    }

    /// How often the service samples the charts in the background.
    pub fn background(&mut self) -> anyhow::Result<Background> {
        match self.call(Call::Settings)? {
            Answer::Settings { background } => Ok(background),
            other => Err(mismatch(other)),
        }
    }

    /// Elevated clients only. Sets how often the service samples the charts in the background (off
    /// at both speeds: it forgets their history).
    pub fn set_background(&mut self, background: Background) -> anyhow::Result<()> {
        match self.call(Call::SetBackground(background))? {
            Answer::Done => Ok(()),
            other => Err(mismatch(other)),
        }
    }

    fn call(&mut self, call: Call) -> anyhow::Result<Answer> {
        self.writer.write(&encode(&call)?)?;
        let reply = self
            .reader
            .read()?
            .context("the service closed the connection")?;
        match decode::<Reply>(reply)? {
            Reply::Answer { len, section } => {
                if let Some((handle, capacity)) = section {
                    self.section = shm::Reader::open(handle, capacity as usize)?;
                }
                decode(self.section.read(len as usize)?)
            }
            Reply::Failed { message } => Err(CallFailed(message).into()),
            other => bail!("unexpected reply: {other:?}"),
        }
    }
}

/// The answer was not the kind the call returns.
fn mismatch(answer: Answer) -> anyhow::Error {
    anyhow::anyhow!("unexpected answer: {answer:?}")
}

impl Privileged for ServiceClient {
    fn elevated(&self) -> bool {
        self.elevated
    }

    fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>> {
        match self.call(Call::OpenProcesses(processes.to_vec()))? {
            Answer::Opened(opened) => Ok(opened),
            other => Err(mismatch(other)),
        }
    }

    fn process_accounts(
        &mut self,
        processes: &[ProcessId],
    ) -> anyhow::Result<Vec<crate::collectors::process_control::ProcessAccount>> {
        match self.call(Call::ProcessAccounts(processes.to_vec()))? {
            Answer::ProcessAccounts(accounts) if accounts.len() == processes.len() => Ok(accounts),
            other => Err(mismatch(other)),
        }
    }

    fn process_ends(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<ProcessEnd>>> {
        match self.call(Call::ProcessEnds(processes.to_vec()))? {
            Answer::Ends(ends) => Ok(ends),
            other => Err(mismatch(other)),
        }
    }

    fn close_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<()> {
        match self.call(Call::CloseProcesses(processes.to_vec()))? {
            Answer::Done => Ok(()),
            other => Err(mismatch(other)),
        }
    }

    fn set_trace(
        &mut self,
        trace: Trace,
        on: bool,
    ) -> anyhow::Result<crate::collectors::privileged::TraceStatus> {
        match self.call(Call::SetTrace(trace, on))? {
            Answer::Trace(counting) => Ok(counting),
            other => Err(mismatch(other)),
        }
    }

    fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>> {
        match self.call(Call::ProcessEvents)? {
            Answer::Events(events) => Ok(events),
            other => Err(mismatch(other)),
        }
    }

    fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>> {
        match self.call(Call::NetworkTraffic)? {
            Answer::Traffic(traffic) => Ok(traffic),
            other => Err(mismatch(other)),
        }
    }

    fn file_io(&mut self) -> anyhow::Result<crate::model::disk::FileIo> {
        match self.call(Call::FileIo)? {
            Answer::Files(files) => Ok(*files),
            other => Err(mismatch(other)),
        }
    }

    fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>> {
        match self.call(Call::DiskIo)? {
            Answer::Disk(bytes) => Ok(bytes),
            other => Err(mismatch(other)),
        }
    }

    fn cache_misses(&mut self) -> anyhow::Result<crate::collectors::privileged::CacheCounts> {
        match self.call(Call::CacheMisses)? {
            Answer::CacheMisses(counts) => Ok(counts),
            other => Err(mismatch(other)),
        }
    }

    fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
        match self.call(Call::EnergyEvents)? {
            Answer::Energy(events) => Ok(events),
            other => Err(mismatch(other)),
        }
    }

    fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
        match self.call(Call::GpuAllocations)? {
            Answer::Allocations(allocations) => Ok(allocations),
            other => Err(mismatch(other)),
        }
    }

    fn begin_profile(&mut self, id: ProcessId) -> anyhow::Result<()> {
        match self.call(Call::BeginProfile(id))? {
            Answer::Done => Ok(()),
            other => Err(mismatch(other)),
        }
    }

    fn end_profile(&mut self) -> anyhow::Result<crate::model::inspection::Profile> {
        match self.call(Call::EndProfile)? {
            Answer::Profile(profile) => Ok(*profile),
            other => Err(mismatch(other)),
        }
    }

    fn kernel_memory(&mut self) -> anyhow::Result<KernelMemory> {
        match self.call(Call::KernelMemory)? {
            Answer::KernelMemory(memory) => Ok(*memory),
            other => Err(mismatch(other)),
        }
    }

    fn thread_details(&mut self, threads: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>> {
        match self.call(Call::ThreadDetails(threads.to_vec()))? {
            Answer::Threads(details) => Ok(details),
            other => Err(mismatch(other)),
        }
    }

    fn command_lines(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<String>>> {
        match self.call(Call::CommandLines(processes.to_vec()))? {
            Answer::CommandLines(lines) => Ok(lines),
            other => Err(mismatch(other)),
        }
    }

    fn scan(&mut self, request: &ScanRequest) -> anyhow::Result<Attribution> {
        match self.call(Call::Scan(request.clone()))? {
            Answer::Scan(attribution) => Ok(*attribution),
            other => Err(mismatch(other)),
        }
    }
}
