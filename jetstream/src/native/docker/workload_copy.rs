use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use base64::Engine;
use conjet_launch_service::initial_files::{self, InitialFile};
use conjet_launch_service::spec::LaunchRequest;
use conjet_launch_service::wire::{Kind, WireError, COPY_LIMIT, MAX_PAYLOAD};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{client, events, ExecStartup, Item, Lifecycle, Owner, Rejected, CHUNK};

pub(super) const UPLOAD_LIMIT: usize = COPY_LIMIT as usize + 64 * 1024;

struct Upload {
    name: String,
    size: u64,
    mode: u32,
    offset: u64,
    digest: [u8; 32],
    tree: bool,
}

impl Upload {
    fn parse(file: &File) -> anyhow::Result<Self> {
        let mut archive = tar::Archive::new(file);
        let mut entries = archive.entries()?;
        let mut entry = entries.next().context("workload archive is empty")??;
        ensure!(
            entry.header().entry_type().is_file(),
            "workload archive requires a regular file"
        );
        ensure!(
            entry.header().uid()? == 0 && entry.header().gid()? == 0,
            "workload archive file has explicit ownership"
        );
        let name = std::str::from_utf8(entry.path_bytes().as_ref())?.to_owned();
        ensure!(
            plain_name(&name),
            "workload archive requires one unqualified file name"
        );
        let upload = Self::regular(&mut entry, name)?;
        ensure!(
            entries.next().transpose()?.is_none(),
            "workload archive requires exactly one file"
        );
        Self::verify_trailer(file, upload.end())?;
        Ok(upload)
    }

    fn owned_members(file: &File, directory: &Path) -> anyhow::Result<Vec<(String, Self)>> {
        ensure!(
            file.metadata()?.len() <= COPY_LIMIT,
            "workload archive exceeds its byte bound"
        );
        let mut archive = tar::Archive::new(file);
        let mut members = Vec::new();
        let mut names = BTreeSet::new();
        let mut end = 0;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?;
            let relative = owned_member_path(&path)?;
            let target = directory.join(relative);
            ensure!(
                names.insert(target.clone()) && members.len() < 512,
                "duplicate member or too many workload archive members"
            );
            let parent = target
                .parent()
                .and_then(Path::to_str)
                .context("invalid archive member parent")?;
            let name = target
                .file_name()
                .and_then(|name| name.to_str())
                .context("invalid archive member name")?;
            let member = Self::regular(&mut entry, name.to_owned())?;
            end = member.end();
            members.push((parent.to_owned(), member));
        }
        Self::verify_trailer(file, end)?;
        Ok(members)
    }

    fn initial_members(
        file: &File,
        directory: &Path,
        copy_uid_gid: bool,
    ) -> anyhow::Result<Vec<InitialFile>> {
        let mut archive = tar::Archive::new(file);
        let mut entries = Vec::new();
        let mut size = 0;
        let mut end = 0;
        for entry in archive.entries()? {
            let mut entry = entry?;
            ensure!(
                entry.header().entry_type().is_file(),
                "initial archive requires regular files"
            );
            let name = entry.path()?;
            let name = if directory == Path::new("/") && name.is_absolute() {
                name.strip_prefix("/")?
            } else {
                &name
            };
            let target = directory.join(owned_member_path(name)?);
            let target = target
                .to_str()
                .context("invalid initial file target")?
                .to_owned();
            let mode = entry.header().mode()?;
            let (uid, gid) = if copy_uid_gid {
                (
                    entry.header().uid()?.try_into()?,
                    entry.header().gid()?.try_into()?,
                )
            } else {
                (0, 0)
            };
            size += entry.size().min(initial_files::MAX_BYTES as u64 + 1);
            ensure!(
                size <= initial_files::MAX_BYTES as u64 && entries.len() < initial_files::MAX_FILES,
                "initial archive exceeds its native launch budget"
            );
            let mut bytes = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut bytes)?;
            end = entry.raw_file_position() + entry.size().div_ceil(512) * 512;
            entries.push(InitialFile {
                target,
                mode,
                uid,
                gid,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
                read_only_task_data: false,
            });
        }
        Self::verify_trailer(file, end)?;
        ensure!(
            initial_files::valid(&entries),
            "invalid initial workload files"
        );
        Ok(entries)
    }

    fn regular(entry: &mut tar::Entry<'_, &File>, name: String) -> anyhow::Result<Self> {
        let size = entry.size();
        let mode = entry.header().mode()?;
        ensure!(
            entry.header().entry_type().is_file() && size <= COPY_LIMIT && mode & !0o777 == 0,
            "workload archive requires a regular file within its size and mode bounds"
        );
        let mut hash = Sha256::new();
        ensure!(
            std::io::copy(entry, &mut hash)? == size,
            "incomplete workload archive entry"
        );
        Ok(Self {
            name,
            size,
            mode,
            offset: entry.raw_file_position(),
            digest: hash.finalize().into(),
            tree: false,
        })
    }

    fn end(&self) -> u64 {
        self.offset + self.size.div_ceil(512) * 512
    }

    fn verify_trailer(mut file: &File, end: u64) -> anyhow::Result<()> {
        file.seek(SeekFrom::Start(end))?;
        let mut trailer = [0; 1024];
        file.read_exact(&mut trailer)?;
        ensure!(
            trailer.iter().all(|byte| *byte == 0),
            "invalid workload archive trailer"
        );
        loop {
            let count = file.read(&mut trailer)?;
            ensure!(
                trailer[..count].iter().all(|byte| *byte == 0),
                "invalid workload archive trailer"
            );
            if count == 0 {
                break;
            }
        }
        Ok(())
    }

    fn tree(mut file: &File) -> anyhow::Result<Self> {
        let size = file.metadata()?.len();
        ensure!(
            size <= COPY_LIMIT,
            "workload archive tree exceeds its byte bound"
        );
        file.rewind()?;
        let mut hash = Sha256::new();
        ensure!(
            std::io::copy(&mut file.take(COPY_LIMIT + 1), &mut hash)? == size,
            "workload archive tree size changed"
        );
        Ok(Self {
            name: "tree".to_owned(),
            size,
            mode: 0,
            offset: 0,
            digest: hash.finalize().into(),
            tree: true,
        })
    }

    fn send(
        &self,
        mut file: &File,
        peer: &mut client::Connection,
        handle: &Value,
        path: &str,
        owned_base: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut archive = json!({
            "path":path,"name":self.name,"size":self.size,"mode":self.mode,"digest":self.digest,
        });
        if self.tree {
            archive["tree"] = json!(true);
        }
        if let Some(base) = owned_base {
            archive["copy_uid_gid"] = json!(true);
            archive["owned_base"] = json!(base);
        }
        if peer.copy_upload && self.size > CHUNK as u64 {
            let request = json!({"handle":handle,"budget_ms":30000,"archive":archive});
            file.seek(SeekFrom::Start(self.offset))?;
            return peer.copy_upload(&request, self.size, file);
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        archive["action"] = json!("begin");
        exchange(peer, handle, archive).context("begin workload archive upload")?;
        file.seek(SeekFrom::Start(self.offset))?;
        let mut offset = 0;
        let mut bytes = [0; CHUNK];
        while offset < self.size {
            ensure!(
                Instant::now() < deadline,
                "workload archive upload timed out"
            );
            let count = (self.size - offset).min(CHUNK as u64) as usize;
            file.read_exact(&mut bytes[..count])?;
            let result = exchange(
                peer,
                handle,
                json!({
                    "action":"write","offset":offset,"data":base64::engine::general_purpose::STANDARD.encode(&bytes[..count]),
                }),
            ).context("write workload archive chunk")?;
            offset += count as u64;
            ensure!(
                result["offset"].as_u64() == Some(offset),
                "invalid archive upload cursor"
            );
        }
        let result = exchange(peer, handle, json!({"action":"commit"}))
            .context("commit workload archive upload")?;
        ensure!(
            result["offset"].as_u64() == Some(self.size),
            "invalid archive upload acknowledgement"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
struct Info {
    name: String,
    directory: bool,
    mode: u32,
    identity: Value,
    #[serde(default)]
    uid: u32,
    #[serde(default)]
    gid: u32,
    link: Option<String>,
}

impl Info {
    fn bytes(&self) -> anyhow::Result<u64> {
        self.identity["bytes"]
            .as_u64()
            .context("invalid archive file size")
    }

    fn modified(&self) -> anyhow::Result<(i64, u32)> {
        let seconds = self.identity["modified"][0]
            .as_i64()
            .context("invalid archive timestamp")?;
        let nanos = self.identity["modified"][1]
            .as_u64()
            .filter(|value| *value < 1_000_000_000)
            .context("invalid archive timestamp")? as u32;
        Ok((seconds, nanos))
    }

    fn header(&self) -> Result<String, Rejected> {
        let bytes = self
            .bytes()
            .map_err(|error| Rejected::internal(error.to_string()))?;
        let (seconds, nanos) = self
            .modified()
            .map_err(|error| Rejected::internal(error.to_string()))?;
        let mode = self.mode
            | if self.directory { 1 << 31 } else { 0 }
            | if self.link.is_some() { 1 << 27 } else { 0 };
        Ok(base64::engine::general_purpose::STANDARD.encode(
            json!({"name":self.name,"size":bytes,"mode":mode,
                   "mtime":events::format_time(seconds, nanos)?,"linkTarget":self.link.as_deref().unwrap_or("")})
            .to_string(),
        ))
    }
}

fn exchange(
    peer: &mut client::Connection,
    handle: &Value,
    operation: Value,
) -> Result<Value, WireError> {
    peer.exchange(
        Kind::Copy,
        Kind::Copy,
        &json!({"boot_id":peer.boot,"handle":handle,"budget_ms":1000,"operation":operation}),
        Duration::from_secs(2),
    )
}

#[derive(Clone, Copy)]
enum ArchiveSource<'a> {
    Workload(&'a Value),
    Image(&'a str),
}

impl ArchiveSource<'_> {
    fn exchange(self, peer: &mut client::Connection, operation: Value) -> Result<Value, WireError> {
        match self {
            Self::Workload(handle) => exchange(peer, handle, operation),
            Self::Image(digest) => peer.exchange(
                Kind::ImageCopy,
                Kind::ImageCopy,
                &json!({"boot_id":peer.boot,"digest":digest,"budget_ms":1000,"operation":operation}),
                Duration::from_secs(2),
            ),
        }
    }
}

struct Export<'a> {
    peer: &'a mut client::Connection,
    source: ArchiveSource<'a>,
    scratch: &'a Path,
    tar: tar::Builder<File>,
    left: u64,
    entries: usize,
    deadline: Instant,
    hardlinks: BTreeMap<(u64, u64), String>,
}

impl<'a> Export<'a> {
    fn new(
        peer: &'a mut client::Connection,
        source: ArchiveSource<'a>,
        scratch: &'a Path,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            peer,
            source,
            scratch,
            tar: tar::Builder::new(tempfile::tempfile_in(scratch)?),
            left: COPY_LIMIT,
            entries: 512,
            deadline: Instant::now() + Duration::from_secs(30),
            hardlinks: BTreeMap::new(),
        })
    }

    fn append(&mut self, path: &str, name: &str, info: &Info, depth: usize) -> anyhow::Result<()> {
        ensure!(
            Instant::now() < self.deadline,
            "workload archive read timed out"
        );
        self.entries = self
            .entries
            .checked_sub(1)
            .context("too many archive entries")?;
        ensure!(
            depth <= 32 && name.len() <= 1024,
            "archive path exceeds its bound"
        );
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(info.mode);
        header.set_uid(info.uid.into());
        header.set_gid(info.gid.into());
        header.set_mtime(u64::try_from(info.modified()?.0)?);
        if let Some(target) = &info.link {
            header.set_entry_type(tar::EntryType::Symlink);
            self.tar.append_link(&mut header, name, target)?;
        } else if info.directory {
            header.set_entry_type(tar::EntryType::Directory);
            self.tar.append_data(&mut header, name, std::io::empty())?;
            let mut listing = self
                .source
                .exchange(
                    self.peer,
                    json!({"action":"list","path":path,"identity":info.identity}),
                )
                .context("list workload archive directory")?;
            let names: Vec<String> = serde_json::from_value(listing["entries"].take())
                .context("invalid workload archive directory list")?;
            ensure!(names.len() <= self.entries, "too many archive entries");
            for child in names {
                ensure!(plain_name(&child), "invalid workload archive child");
                let child_path = format!("{}/{child}", path.trim_end_matches('/'));
                let child_name = format!("{name}/{child}");
                let child_info: Info = serde_json::from_value(
                    self.source
                        .exchange(self.peer, json!({"action":"stat","path":child_path}))?,
                )?;
                self.append(&child_path, &child_name, &child_info, depth + 1)?;
            }
            let final_info: Info = serde_json::from_value(
                self.source
                    .exchange(self.peer, json!({"action":"stat","path":path}))?,
            )?;
            ensure!(
                info.identity == final_info.identity,
                "workload directory changed during export"
            );
        } else {
            let identity = (
                info.identity["device"]
                    .as_u64()
                    .context("missing archive device")?,
                info.identity["inode"]
                    .as_u64()
                    .context("missing archive inode")?,
            );
            if let Some(original) = self.hardlinks.get(&identity) {
                header.set_entry_type(tar::EntryType::Link);
                self.tar.append_link(&mut header, name, original)?;
            } else {
                self.file(path, name, info, header)?;
                self.hardlinks.insert(identity, name.to_owned());
            }
        }
        Ok(())
    }

    fn file(
        &mut self,
        path: &str,
        name: &str,
        info: &Info,
        mut header: tar::Header,
    ) -> anyhow::Result<()> {
        let size = info.bytes()?;
        self.left = self
            .left
            .checked_sub(size)
            .context("archive files exceed their byte bound")?;
        header.set_size(size);
        header.set_entry_type(tar::EntryType::Regular);
        if let (true, ArchiveSource::Workload(handle)) =
            (self.peer.copy_download && size > CHUNK as u64, self.source)
        {
            let mut entry = self.tar.append_writer(&mut header, name)?;
            let budget = self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            ensure!(budget > 0, "workload archive read timed out");
            self.peer.copy_download(
                &json!({"handle":handle,"path":path,"identity":info.identity,"budget_ms":budget}),
                size,
                &mut entry,
            )?;
            entry.finish()?;
        } else {
            let data = read_archive_chunks(
                self.peer,
                self.source,
                self.scratch,
                info,
                path,
                self.deadline,
            )?;
            self.tar.append_data(&mut header, name, data)?;
        }
        Ok(())
    }

    fn finish(self) -> anyhow::Result<File> {
        let mut archive = self.tar.into_inner()?;
        archive.rewind()?;
        Ok(archive)
    }
}

fn plain_name(name: &str) -> bool {
    name.len() <= 255 && !name.contains(['/', '\0']) && !matches!(name, "" | "." | "..")
}

fn owned_member_path(path: &Path) -> anyhow::Result<PathBuf> {
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir if relative.as_os_str().is_empty() => {}
            Component::Normal(name)
                if name.to_str().is_some_and(|name| {
                    plain_name(name) && !name.chars().any(char::is_control)
                }) =>
            {
                relative.push(name)
            }
            _ => anyhow::bail!("invalid owned workload archive member path"),
        }
    }
    ensure!(
        !relative.as_os_str().is_empty()
            && relative.as_os_str().len() <= 1024
            && relative.components().count() <= 32,
        "invalid owned workload archive member bounds"
    );
    Ok(relative)
}

fn read_archive_chunks(
    peer: &mut client::Connection,
    source: ArchiveSource<'_>,
    scratch: &std::path::Path,
    info: &Info,
    path: &str,
    deadline: Instant,
) -> anyhow::Result<File> {
    let size = info.bytes()?;
    let mut data = tempfile::tempfile_in(scratch)?;
    let mut offset = 0;
    while offset < size {
        ensure!(Instant::now() < deadline, "workload archive read timed out");
        let reply = source.exchange(
            peer,
            json!({
                "action":"read","path":path,"identity":info.identity,"offset":offset,
            }),
        )?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(
            reply["data"]
                .as_str()
                .context("missing workload archive bytes")?,
        )?;
        let next = offset + bytes.len() as u64;
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= CHUNK
                && next <= size
                && reply["offset"].as_u64() == Some(offset)
                && reply["next_offset"].as_u64() == Some(next)
                && reply["eof"].as_bool() == Some(next == size),
            "invalid workload archive chunk",
        );
        data.write_all(&bytes)?;
        offset = next;
    }
    data.rewind()?;
    Ok(data)
}

impl Owner {
    pub(super) fn workload_archive(
        &self,
        item: &Item,
        path: &str,
        head: bool,
    ) -> Result<(String, Option<File>), Rejected> {
        let _control = item.control.lock().unwrap();
        let read_image = {
            let state = item.state();
            !state.started
                && state.generation == 0
                && !state.removed
                && state.initial_files.is_empty()
        };
        let handle;
        let source = if read_image {
            ArchiveSource::Image(
                item.container.spec["image_digest"]
                    .as_str()
                    .ok_or_else(|| Rejected::internal("container has no verified image"))?,
            )
        } else {
            handle = archive_handle(item)?;
            ArchiveSource::Workload(&handle)
        };
        let (lookup, contents_only) = match path.trim_end_matches('/').strip_suffix("/.") {
            Some("") => ("/", true),
            Some(parent) => (parent, true),
            None => (path, false),
        };
        let path = archive_path(lookup)?;
        let mut peer = self.scoped_peer()?;
        let stat = source
            .exchange(&mut peer, json!({"action":"stat","path":path}))
            .map_err(|error| match error {
                WireError::PeerError(code) if code == "not_found" => {
                    Rejected(404, "native workload path was not found".into())
                }
                WireError::PeerError(code) => {
                    Rejected::bad(format!("native workload archive rejected: {code}"))
                }
                _ => Rejected::internal(error.to_string()),
            })?;
        let info: Info = serde_json::from_value(stat)
            .map_err(|_| Rejected::internal("invalid native file metadata"))?;
        let stat = info.header()?;
        if head {
            return Ok((stat, None));
        }
        if contents_only && !info.directory {
            return Err(Rejected::bad("archive contents require a directory"));
        }
        let name = if contents_only || path == "/" {
            "."
        } else {
            if !plain_name(&info.name) {
                return Err(Rejected::internal("invalid workload archive member name"));
            }
            &info.name
        };
        let scratch = self
            .archive_root
            .as_deref()
            .ok_or_else(|| Rejected(501, "native archive scratch is not configured".into()))?;
        let archive = (|| {
            let mut export = Export::new(&mut peer, source, scratch)?;
            export.append(&path, name, &info, 0)?;
            export.finish()
        })()
        .map_err(|error| Rejected::internal(format!("{error:#}")))?;
        Ok((stat, Some(archive)))
    }

    pub(super) fn workload_upload(
        &self,
        item: &Item,
        path: &str,
        file: &File,
        copy_uid_gid: bool,
    ) -> Result<(), Rejected> {
        let path = archive_path(path)?;
        let _control = item.control.lock().unwrap();
        if !item.state().started {
            return self.stage_initial_files(item, Path::new(&path), file, copy_uid_gid);
        }
        let uploads = if copy_uid_gid {
            Upload::owned_members(file, Path::new(&path))
        } else {
            Upload::parse(file)
                .or_else(|_| Upload::tree(file))
                .map(|upload| vec![(path.clone(), upload)])
        }
        .map_err(|error| Rejected::bad(format!("invalid workload archive: {error}")))?;
        let handle = archive_handle(item)?;
        let mut peer = self.scoped_peer()?;
        for (directory, upload) in uploads {
            upload
                .send(
                    file,
                    &mut peer,
                    &handle,
                    &directory,
                    copy_uid_gid.then_some(path.as_str()),
                )
                .map_err(|error| match error.downcast_ref::<WireError>() {
                    Some(WireError::PeerError(code)) if code == "not_found" => {
                        Rejected(404, "native archive destination was not found".into())
                    }
                    Some(WireError::PeerError(_)) => Rejected::bad(format!("{error:#}")),
                    _ => Rejected::internal(format!("{error:#}")),
                })?;
        }
        Ok(())
    }

    pub(super) fn stage_swarm_task_data(&self, id: &str, payload: &[u8]) -> Result<(), Rejected> {
        let files: Vec<InitialFile> = serde_json::from_slice(payload)
            .map_err(|_| Rejected::bad("invalid Swarm task data"))?;
        if files.is_empty()
            || files.iter().any(|file| !file.read_only_task_data)
            || !initial_files::valid(&files)
        {
            return Err(Rejected::bad("invalid read-only Swarm task data"));
        }
        let item = self.lookup(id)?;
        let task = item.container.config["Labels"]["com.docker.swarm.task.id"]
            .as_str()
            .unwrap_or_default();
        if item.container.id != id
            || !item.container.auto_remove
            || task.len() != 25
            || !task.bytes().all(|value| value.is_ascii_alphanumeric())
            || item.container.config["Labels"]["dev.conjet.swarm.profile"]
                .as_str()
                .is_none()
        {
            return Err(Rejected::bad("target is not a disposable Swarm task"));
        }
        let _control = item.control.lock().unwrap();
        let ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        if ledger.closing
            || ledger.poisoned
            || state.removed
            || state.started
            || (!state.initial_files.is_empty() && state.initial_files != files)
        {
            return Err(Rejected(
                409,
                "Swarm task data admission was already resolved".into(),
            ));
        }
        validate_initial_launch(&item, None, &files)?;
        state.initial_files = files;
        // Keep only the terminal Docker metadata until Swarm's executor reads
        // the status and removes the task. No retained layer or files exist.
        state.retain_swarm_result = true;
        Ok(())
    }

    fn stage_initial_files(
        &self,
        item: &Item,
        path: &Path,
        archive: &File,
        copy_uid_gid: bool,
    ) -> Result<(), Rejected> {
        let incoming = Upload::initial_members(archive, path, copy_uid_gid)
            .map_err(|error| Rejected::bad(format!("invalid initial workload archive: {error}")))?;
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        if ledger.closing || ledger.poisoned || state.removed {
            return Err(Rejected(
                409,
                "native container is draining or unavailable".into(),
            ));
        }
        let mut files = state.initial_files.clone();
        for next in incoming {
            if let Some(index) = files.iter().position(|file| file.target == next.target) {
                files[index] = next;
            } else {
                files.push(next);
            }
        }
        let spec = Self::generation_spec(item, &state);
        validate_initial_launch(item, spec.as_ref(), &files)?;
        if ledger.saved_containers.contains_key(&item.container.id) {
            let mut records = ledger.saved_containers.clone();
            records
                .get_mut(&item.container.id)
                .expect("saved container")
                .initial_files
                .clone_from(&files);
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                ledger.poisoned = true;
                return Err(error);
            }
        }
        state.initial_files = files;
        Ok(())
    }

    pub(super) fn initial_files_installed(
        &self,
        item: &Item,
        generation: u64,
    ) -> Result<(), Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        if state.generation != generation {
            return Err(Rejected::internal(
                "initial workload file generation changed",
            ));
        }
        if ledger
            .saved_containers
            .get(&item.container.id)
            .is_some_and(|record| !record.initial_files.is_empty())
        {
            let mut records = ledger.saved_containers.clone();
            records
                .get_mut(&item.container.id)
                .expect("saved container")
                .initial_files
                .clear();
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                ledger.poisoned = true;
                return Err(error);
            }
        }
        state.initial_files.clear();
        Ok(())
    }
}

pub(super) fn validate_initial_launch(
    item: &Item,
    spec: Option<&Value>,
    files: &[InitialFile],
) -> Result<(), Rejected> {
    if files.is_empty() {
        return Ok(());
    }
    let mut spec = spec.unwrap_or(&item.container.spec).clone();
    if let Some(bind) = &item.container.bind {
        spec["binds"] = json!(bind
            .preview()
            .map_err(|_| Rejected::bad("initial bind source unavailable"))?);
    }
    let request = json!({
        "boot_id": "0".repeat(32), "sequence": u64::MAX, "operation_id": "0".repeat(32),
        "budget_ms": 30_000, "spec": spec, "initial_files": files,
    });
    let bytes = serde_json::to_vec(&request)
        .map_err(|_| Rejected::bad("cannot encode initial workload files"))?;
    if bytes.len() > MAX_PAYLOAD {
        return Err(Rejected::bad(
            "initial archive exceeds its native launch budget",
        ));
    }
    serde_json::from_value::<LaunchRequest>(request)
        .map_err(|_| Rejected::bad("invalid initial workload launch shape"))?
        .validate_oci()
        .map_err(|_| {
            Rejected::bad("initial archive overlaps a mount or violates the workload file limits")
        })?;
    Ok(())
}

pub(super) fn archive_handle(item: &Item) -> Result<Value, Rejected> {
    let unavailable = |state: &Lifecycle| {
        !state.started || state.removed || state.terminal.is_some() || state.error.is_some()
    };
    {
        let mut state = item.state();
        // Admission can report the handle before the guest exposes the root.
        if !unavailable(&state) && state.exec_startup == ExecStartup::Unobserved {
            state.exec_startup = ExecStartup::Awaiting;
        }
    }
    let state = item.wait_for(
        |state| unavailable(state) || state.exec_startup == ExecStartup::Ready,
        2,
    )?;
    if unavailable(&state) {
        return Err(Rejected(
            409,
            "archive requires a running native workload".into(),
        ));
    }
    state
        .native_handle
        .clone()
        .ok_or_else(|| Rejected(409, "native workload is still preparing".into()))
}

fn archive_path(path: &str) -> Result<String, Rejected> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.starts_with('/') {
            Ok("/".into())
        } else {
            Err(Rejected::bad("missing workload archive path"))
        };
    }
    if path.starts_with('/') {
        Ok(trimmed.into())
    } else {
        Ok(format!("/{trimmed}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_archive_accepts_compose_absolute_target_only_at_container_root() {
        let mut file = tempfile::tempfile().unwrap();
        let mut archive = tar::Builder::new(&file);
        let mut header = tar::Header::new_gnu();
        let path = b"/run/secrets/value";
        header.as_mut_bytes()[..path.len()].copy_from_slice(path);
        header.set_mode(0o400);
        header.set_uid(1234);
        header.set_gid(2345);
        header.set_size(4);
        header.set_cksum();
        archive.append(&header, b"seed".as_slice()).unwrap();
        archive.finish().unwrap();
        drop(archive);
        file.rewind().unwrap();
        let entries = Upload::initial_members(&file, Path::new("/"), true).unwrap();
        let [entry] = entries.as_slice() else {
            panic!("expected one staged file")
        };
        assert_eq!(entry.target, "/run/secrets/value");
        assert_eq!((entry.mode, entry.uid, entry.gid), (0o400, 1234, 2345));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&entry.data)
                .unwrap(),
            b"seed"
        );
        file.rewind().unwrap();
        assert!(Upload::initial_members(&file, Path::new("/tmp"), true).is_err());
    }

    #[test]
    fn owned_archive_admits_bounded_nested_regular_members() {
        let mut file = tempfile::tempfile().unwrap();
        let mut archive = tar::Builder::new(&file);
        for (path, contents) in [
            ("tmp/sync/source", &b"first"[..]),
            ("tmp/sync/other", &b"second"[..]),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_mode(0o644);
            header.set_uid(501);
            header.set_gid(20);
            header.set_size(contents.len() as u64);
            archive.append_data(&mut header, path, contents).unwrap();
        }
        archive.finish().unwrap();
        drop(archive);
        file.rewind().unwrap();
        let entries = Upload::owned_members(&file, Path::new("/")).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0].0.as_str(), entries[0].1.name.as_str()),
            ("/tmp/sync", "source")
        );
        assert_eq!(
            entries[0].1.digest,
            <[u8; 32]>::from(Sha256::digest(b"first"))
        );
        assert_eq!(
            (entries[1].0.as_str(), entries[1].1.name.as_str()),
            ("/tmp/sync", "other")
        );
        for value in ["/tmp/source", "../source", "tmp/../source", "."] {
            assert!(owned_member_path(Path::new(value)).is_err());
        }
    }
}
