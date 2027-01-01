//! File transfer in both directions.
//!
//! Each transfer has its own thread, because a disk or a macOS permission prompt can block.
//! A thread stops when the channel from `Files` closes.

use crate::proto::{Common, HostMsg, MAX_FILE_CHUNK, NOTICE_ERROR, NOTICE_INFO};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL};
use objc2_foundation::NSURL;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

/// Maximum data without a `FileAck`.
const WINDOW: u64 = 1 << 20;
/// The high bit keeps host ids apart from viewer ids. `FileCancel` does not tell the direction.
const FIRST_HOST_ID: u32 = 1 << 31;
/// Maximum length of a macOS file name in bytes.
const MAX_NAME: usize = 255;

/// Cancels transfers and deletes partial files on drop.
pub struct Files {
    out: mpsc::Sender<HostMsg>,
    dir: PathBuf,
    receiving: HashMap<u32, Receiving>,
    sending: Option<Sending>,
    next_id: u32,
}

impl Files {
    /// `out` has a small capacity. The session drains it only when no video waits.
    pub fn new(out: mpsc::Sender<HostMsg>) -> Files {
        let home = std::env::home_dir().unwrap_or_default();
        Files::with_dir(out, home.join("Downloads"))
    }

    fn with_dir(out: mpsc::Sender<HostMsg>, dir: PathBuf) -> Files {
        Files {
            out,
            dir,
            receiving: HashMap::new(),
            sending: None,
            next_id: FIRST_HOST_ID,
        }
    }

    /// Handles the `File*` messages. Ignores others.
    pub fn handle(&mut self, msg: Common) {
        match msg {
            Common::FileBegin { id, size, name } => {
                let transfer = Receiving::start(self.out.clone(), &self.dir, id, size, &name);
                self.receiving.insert(id, transfer);
            }
            Common::FileChunk { id, data } => {
                if let Some(r) = self.receiving.get(&id) {
                    // An error means that the thread failed and told the viewer.
                    let _ = r.chunks.send(Some(data));
                }
            }
            Common::FileEnd { id } => {
                if let Some(mut r) = self.receiving.remove(&id) {
                    // The thread now owns the partial file.
                    r.partial = None;
                    let _ = r.chunks.send(None);
                }
            }
            Common::FileCancel { id } => {
                self.receiving.remove(&id);
                self.reply(Reply::Cancel(id));
            }
            Common::FileAck { id, received } => self.reply(Reply::Ack(id, received)),
            _ => {}
        }
    }

    fn reply(&self, reply: Reply) {
        if let Some(s) = &self.sending {
            // An error means that the thread has finished.
            let _ = s.replies.send(reply);
        }
    }

    /// Ends all transfers. Returns the ids of those from the viewer.
    pub fn stop(&mut self) -> Vec<u32> {
        // The thread ends when its replies stop.
        self.sending = None;
        self.receiving.drain().map(|(id, _)| id).collect()
    }

    /// Sends the files that are on the Mac clipboard.
    pub fn send_copied(&mut self) {
        self.send(|| autoreleasepool(|_| copied_files(&crate::clipboard::general())));
    }

    /// `list` runs on the transfer thread.
    fn send(&mut self, list: impl FnOnce() -> Vec<PathBuf> + Send + 'static) {
        if self
            .sending
            .as_ref()
            .is_some_and(|s| !s.thread.is_finished())
        {
            // If the queue is full, the viewer already sees progress.
            let _ = self
                .out
                .try_send(notice(NOTICE_INFO, "A file transfer is in progress".into()));
            return;
        }
        let (replies, rx) = std_mpsc::channel();
        let out = self.out.clone();
        let first_id = self.next_id;
        // Each batch gets its own id range, so late replies cannot match a new file.
        self.next_id = first_id.wrapping_add(1 << 16) | FIRST_HOST_ID;
        let thread = thread::spawn(move || {
            // An error means that the session ended.
            let _ = send_all(&out, &rx, first_id, list());
        });
        self.sending = Some(Sending { replies, thread });
    }
}

fn notice(code: u8, text: String) -> HostMsg {
    HostMsg::Notice { code, text }
}

/// Tells the viewer that a transfer failed.
fn fail(out: &mpsc::Sender<HostMsg>, id: u32, text: String) -> Result<(), Closed> {
    put(out, HostMsg::Common(Common::FileCancel { id }))?;
    put(out, notice(NOTICE_ERROR, text))
}

/// The session ended.
struct Closed;

fn put(out: &mpsc::Sender<HostMsg>, msg: HostMsg) -> Result<(), Closed> {
    out.blocking_send(msg).map_err(|_| Closed)
}

// Viewer to Mac

struct Receiving {
    /// `None` is the end of the file. A closed channel is a cancel.
    chunks: std_mpsc::Sender<Option<Vec<u8>>>,
    partial: Option<PathBuf>,
}

impl Receiving {
    fn start(out: mpsc::Sender<HostMsg>, dir: &Path, id: u32, size: u64, name: &str) -> Receiving {
        let (chunks, rx) = std_mpsc::channel();
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let partial = dir.join(format!("expose-desk-{time:x}-{id:x}.part"));
        let (path, name) = (partial.clone(), clean_name(name));
        thread::spawn(move || {
            let result = receive(&path, &name, size, &rx, |received| {
                let _ = put(&out, HostMsg::Common(Common::FileAck { id, received }));
            });
            if let Err(e) = result {
                let _ = fs::remove_file(&path);
                if e.kind() != ErrorKind::Interrupted {
                    let _ = fail(&out, id, format!("Cannot save {name}: {e}"));
                }
            }
        });
        Receiving {
            chunks,
            partial: Some(partial),
        }
    }
}

impl Drop for Receiving {
    fn drop(&mut self) {
        // The thread also does this, but the process can exit before that.
        if let Some(partial) = &self.partial {
            let _ = fs::remove_file(partial);
        }
    }
}

/// Returns `Interrupted` after a cancel.
fn receive(
    partial: &Path,
    name: &str,
    size: u64,
    chunks: &std_mpsc::Receiver<Option<Vec<u8>>>,
    ack: impl Fn(u64),
) -> io::Result<()> {
    let wrong_size = || io::Error::new(ErrorKind::InvalidData, "the size is wrong");
    let mut file = File::create_new(partial)?;
    let mut received = 0;
    while let Some(data) = chunks.recv().map_err(|_| ErrorKind::Interrupted)? {
        received += data.len() as u64;
        if received > size {
            return Err(wrong_size());
        }
        file.write_all(&data)?;
        ack(received);
    }
    if received != size {
        return Err(wrong_size());
    }
    let dir = partial.parent().unwrap_or(partial);
    // The empty file reserves the name, so the rename replaces only our own file.
    let target = reserve(dir, name)?;
    fs::rename(partial, &target).inspect_err(|_| {
        let _ = fs::remove_file(&target);
    })
}

/// The last path component, without control characters.
fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    match name.rsplit(['/', '\\']).find(|part| !part.is_empty()) {
        None | Some("." | "..") => "file".into(),
        Some(last) => last.into(),
    }
}

/// Creates an empty file with a new name: `a.txt`, then `a (1).txt`.
fn reserve(dir: &Path, name: &str) -> io::Result<PathBuf> {
    // A dot at the start is not an extension.
    let (stem, ext) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    let mut n = 0;
    loop {
        let end = match n {
            0 => ext.to_owned(),
            _ => format!(" ({n}){ext}"),
        };
        let mut cut = stem.len().min(MAX_NAME.saturating_sub(end.len()));
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        let path = dir.join(format!("{}{end}", &stem[..cut]));
        match File::create_new(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

// Mac to viewer

struct Sending {
    replies: std_mpsc::Sender<Reply>,
    thread: JoinHandle<()>,
}

enum Reply {
    Ack(u32, u64),
    Cancel(u32),
}

fn copied_files(board: &NSPasteboard) -> Vec<PathBuf> {
    let items = board.pasteboardItems();
    items
        .iter()
        .flatten()
        // SAFETY: AppKit sets this constant at load.
        .filter_map(|item| item.stringForType(unsafe { NSPasteboardTypeFileURL }))
        // Finder can use a file reference URL, which has no path in its text.
        .filter_map(|text| NSURL::URLWithString(&text)?.filePathURL()?.to_file_path())
        .collect()
}

fn send_all(
    out: &mpsc::Sender<HostMsg>,
    replies: &std_mpsc::Receiver<Reply>,
    first_id: u32,
    list: Vec<PathBuf>,
) -> Result<(), Closed> {
    if list.is_empty() {
        put(
            out,
            notice(NOTICE_INFO, "No files on the Mac clipboard".into()),
        )?;
    }
    for (id, path) in (first_id..).zip(list) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match fs::metadata(&path) {
            // This also skips a named pipe, which would block.
            Ok(m) if !m.is_file() => {
                put(out, notice(NOTICE_INFO, format!("Skipped folder {name}")))?;
            }
            Ok(m) => match File::open(&path) {
                Ok(file) => send_file(out, replies, id, file, m.len(), &name)?,
                Err(e) => put(
                    out,
                    notice(NOTICE_ERROR, format!("Cannot read {name}: {e}")),
                )?,
            },
            Err(e) => put(
                out,
                notice(NOTICE_ERROR, format!("Cannot read {name}: {e}")),
            )?,
        }
    }
    Ok(())
}

/// Returns after the viewer has all data, cancels, or the read fails.
fn send_file(
    out: &mpsc::Sender<HostMsg>,
    replies: &std_mpsc::Receiver<Reply>,
    id: u32,
    mut file: File,
    size: u64,
    name: &str,
) -> Result<(), Closed> {
    let begin = Common::FileBegin {
        id,
        size,
        name: name.into(),
    };
    put(out, HostMsg::Common(begin))?;
    let end = || put(out, HostMsg::Common(Common::FileEnd { id }));
    if size == 0 {
        return end();
    }
    let (mut sent, mut acked) = (0, 0);
    loop {
        let next = (size - sent).min(MAX_FILE_CHUNK as u64);
        // Wait if the window is full, and for the last data. Otherwise only read what is there.
        let wait = if next == 0 {
            acked < size
        } else {
            sent + next - acked > WINDOW
        };
        let reply = if wait {
            Some(replies.recv().map_err(|_| Closed)?)
        } else {
            match replies.try_recv() {
                Ok(reply) => Some(reply),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => return Err(Closed),
            }
        };
        match reply {
            Some(Reply::Cancel(i)) if i == id => return Ok(()),
            Some(Reply::Ack(i, n)) if i == id => acked = n.clamp(acked, sent),
            Some(_) => {}
            None if next == 0 => return Ok(()),
            None => {
                let mut data = vec![0; next as usize];
                if let Err(e) = file.read_exact(&mut data) {
                    return fail(out, id, format!("Cannot read {name}: {e}"));
                }
                put(out, HostMsg::Common(Common::FileChunk { id, data }))?;
                sent += next;
                if sent == size {
                    end()?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::NSPasteboardWriting;
    use objc2_foundation::NSArray;
    use std::time::{Duration, Instant};

    /// A new folder that is deleted at the end of the test.
    struct Temp(PathBuf);

    impl Temp {
        fn new(test: &str) -> Temp {
            let dir =
                std::env::temp_dir().join(format!("expose-desk-{}-{test}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Temp(dir)
        }
        fn files(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
        fn write(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, data).unwrap();
            path
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn wait_until(what: impl Fn() -> bool) {
        let start = Instant::now();
        while !what() {
            assert!(start.elapsed() < Duration::from_secs(5), "timeout");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn files(temp: &Temp, capacity: usize) -> (Files, mpsc::Receiver<HostMsg>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Files::with_dir(tx, temp.0.clone()), rx)
    }

    fn next(rx: &mut mpsc::Receiver<HostMsg>) -> Common {
        match rx.blocking_recv().unwrap() {
            HostMsg::Common(c) => c,
            other => panic!("{other:?}"),
        }
    }

    fn bytes(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 + i / 251) as u8).collect()
    }

    fn begin(id: u32, size: u64, name: &str) -> Common {
        let name = name.into();
        Common::FileBegin { id, size, name }
    }

    fn chunk(id: u32, data: &[u8]) -> Common {
        let data = data.to_vec();
        Common::FileChunk { id, data }
    }

    /// Expects a cancel and an error notice.
    fn assert_failed(rx: &mut mpsc::Receiver<HostMsg>, id: u32) {
        assert_eq!(next(rx), Common::FileCancel { id });
        let msg = rx.blocking_recv().unwrap();
        assert!(matches!(msg, HostMsg::Notice { code, .. } if code == NOTICE_ERROR));
    }

    #[test]
    fn cleans_names() {
        for (name, want) in [
            ("a.txt", "a.txt"),
            ("../../etc/passwd", "passwd"),
            ("/abs/é.txt", "é.txt"),
            ("C:\\dir\\b.txt", "b.txt"),
            ("dir/", "dir"),
            ("a\0b\n.txt", "ab.txt"),
            ("", "file"),
            ("\0", "file"),
            ("/", "file"),
            (".", "file"),
            ("..", "file"),
            ("x/..", "file"),
            (".\0.", "file"),
        ] {
            assert_eq!(clean_name(name), want, "{name:?}");
        }
    }

    #[test]
    fn reserves_new_names() {
        let t = Temp::new("names");
        let name = |n: &str| {
            let path = reserve(&t.0, n).unwrap();
            path.file_name().unwrap().to_str().unwrap().to_owned()
        };
        assert_eq!(name("a.txt"), "a.txt");
        assert_eq!(name("a.txt"), "a (1).txt");
        assert_eq!(name("a.txt"), "a (2).txt");
        assert_eq!(name(".env"), ".env");
        assert_eq!(name(".env"), ".env (1)");
        let long = format!("{}.txt", "é".repeat(200));
        for _ in 0..2 {
            let n = name(&long);
            assert!(n.len() <= MAX_NAME && n.ends_with(".txt"));
        }
    }

    #[test]
    fn receives_without_replacing() {
        let t = Temp::new("receive");
        t.write("a.bin", b"old");
        let (mut f, mut rx) = files(&t, 1);
        let data = bytes(200_000);
        f.handle(begin(1, data.len() as u64, "../a.bin"));
        let mut total = 0;
        for part in data.chunks(MAX_FILE_CHUNK) {
            f.handle(chunk(1, part));
            total += part.len() as u64;
            let ack = Common::FileAck {
                id: 1,
                received: total,
            };
            assert_eq!(next(&mut rx), ack);
        }
        f.handle(Common::FileEnd { id: 1 });
        wait_until(|| t.files() == ["a (1).bin", "a.bin"]);
        assert!(fs::read(t.0.join("a (1).bin")).unwrap() == data);
        assert_eq!(fs::read(t.0.join("a.bin")).unwrap(), b"old");
    }

    #[test]
    fn receives_an_empty_file_and_ends_after_drop() {
        let t = Temp::new("empty");
        let (mut f, _rx) = files(&t, 1);
        f.handle(begin(1, 0, "empty"));
        f.handle(Common::FileEnd { id: 1 });
        drop(f);
        wait_until(|| t.files() == ["empty"]);
    }

    #[test]
    fn rejects_a_wrong_size() {
        let t = Temp::new("size");
        let (mut f, mut rx) = files(&t, 4);
        f.handle(begin(1, 4, "short"));
        f.handle(chunk(1, b"abc"));
        f.handle(Common::FileEnd { id: 1 });
        assert_eq!(next(&mut rx), Common::FileAck { id: 1, received: 3 });
        assert_failed(&mut rx, 1);
        f.handle(begin(2, 4, "long"));
        f.handle(chunk(2, b"abcde"));
        assert_failed(&mut rx, 2);
        assert!(t.files().is_empty());
    }

    #[test]
    fn deletes_partial_files_on_cancel_and_drop() {
        let t = Temp::new("cancel");
        let (mut f, mut rx) = files(&t, 4);
        for id in [1, 2] {
            f.handle(begin(id, 10, "x"));
            f.handle(chunk(id, b"abc"));
            next(&mut rx);
        }
        assert_eq!(t.files().len(), 2);
        f.handle(Common::FileCancel { id: 1 });
        assert_eq!(t.files().len(), 1);
        drop(f);
        assert!(t.files().is_empty());
    }

    #[test]
    fn sends_files_inside_the_window() {
        let t = Temp::new("send");
        let data = bytes(3 * WINDOW as usize + 5);
        let list = vec![
            t.0.clone(),
            t.write("empty", b""),
            t.write("big.bin", &data),
            t.0.join("missing"),
        ];
        let (mut f, mut rx) = files(&t, 2);
        f.send(move || list);

        let folder = rx.blocking_recv().unwrap();
        assert!(matches!(folder, HostMsg::Notice { code, .. } if code == NOTICE_INFO));
        let id = FIRST_HOST_ID + 1;
        assert_eq!(next(&mut rx), begin(id, 0, "empty"));
        assert_eq!(next(&mut rx), Common::FileEnd { id });
        let id = id + 1;
        assert_eq!(next(&mut rx), begin(id, data.len() as u64, "big.bin"));

        let mut got = Vec::new();
        while got.len() < data.len() {
            let window = (data.len() - got.len()).min(WINDOW as usize);
            let target = got.len() + window / MAX_FILE_CHUNK * MAX_FILE_CHUNK;
            let target = if window < WINDOW as usize {
                data.len()
            } else {
                target
            };
            while got.len() < target {
                match next(&mut rx) {
                    Common::FileChunk { id: i, data } if i == id => got.extend(data),
                    other => panic!("{other:?}"),
                }
            }
            if got.len() < data.len() {
                // The window is full, so nothing more can come.
                thread::sleep(Duration::from_millis(30));
                assert!(rx.try_recv().is_err());
            }
            let received = got.len() as u64;
            f.handle(Common::FileAck { id, received });
        }
        assert!(got == data);
        assert_eq!(next(&mut rx), Common::FileEnd { id });
        let missing = rx.blocking_recv().unwrap();
        assert!(matches!(missing, HostMsg::Notice { code, .. } if code == NOTICE_ERROR));
        wait_until(|| f.sending.as_ref().unwrap().thread.is_finished());
    }

    #[test]
    fn cancel_and_drop_stop_the_sender() {
        let t = Temp::new("stop");
        let path = t.write("big.bin", &bytes(2 * WINDOW as usize));
        let (mut f, mut rx) = files(&t, 64);
        let list = vec![path.clone(), path];
        f.send(move || list);
        let id = FIRST_HOST_ID;
        assert!(matches!(next(&mut rx), Common::FileBegin { id: i, .. } if i == id));
        f.handle(Common::FileCancel { id });
        // The second file starts and stops at the full window.
        while !matches!(next(&mut rx), Common::FileBegin { id: i, .. } if i == id + 1) {}
        for _ in 0..WINDOW as usize / MAX_FILE_CHUNK {
            next(&mut rx);
        }
        f.send(Vec::new);
        let busy = rx.blocking_recv().unwrap();
        assert!(matches!(busy, HostMsg::Notice { code, .. } if code == NOTICE_INFO));
        drop(f);
        assert!(rx.blocking_recv().is_none());
    }

    #[test]
    fn finds_copied_files() {
        let t = Temp::new("copied");
        let paths = [t.write("a é%20.txt", b"a"), t.write("b", b"b")];
        let board = NSPasteboard::pasteboardWithUniqueName();
        assert!(copied_files(&board).is_empty());
        let a = NSURL::from_file_path(&paths[0]).unwrap();
        let b = NSURL::from_file_path(&paths[1]).unwrap();
        // Finder writes this kind of URL.
        let b = b.fileReferenceURL().unwrap();
        let urls: [&ProtocolObject<dyn NSPasteboardWriting>; 2] =
            [ProtocolObject::from_ref(&*a), ProtocolObject::from_ref(&*b)];
        board.clearContents();
        assert!(board.writeObjects(&NSArray::from_slice(&urls)));
        let found: Vec<_> = copied_files(&board)
            .iter()
            .map(|p| p.canonicalize().unwrap())
            .collect();
        assert_eq!(found, paths.map(|p| p.canonicalize().unwrap()));
    }
}
