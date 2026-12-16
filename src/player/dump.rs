//! G9 debug switch: `SPNDL_PCM_DUMP=<path>` writes every sample the output
//! callback consumes from the ring (before volume, real ring frames only, no
//! silence) to `<path>` as raw s16le interleaved stereo. With a 44.1 kHz
//! output this is sample for sample the stream a continuous disc read gives,
//! so the two can be compared with `cmp`. The total underrun frame count is
//! kept up to date in `<path>.underrun`.
//!
//! The callback never touches the file: it hands each block to a writer
//! thread over a channel.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

/// Name of the environment variable that turns the dump on.
pub const ENV: &str = "SPNDL_PCM_DUMP";

/// One consumed block and the underrun total at that moment.
type Msg = (Vec<i16>, u64);

/// The callback's end of the dump channel.
pub struct DumpTx(Sender<Msg>);

impl DumpTx {
    /// Queue one block; never blocks. A dead writer is ignored.
    pub fn send(&self, samples: Vec<i16>, underrun: u64) {
        let _ = self.0.send((samples, underrun));
    }
}

/// `round(x * 32768)`, clamped to i16.
pub fn to_s16(x: f32) -> i16 {
    (x * 32768.0)
        .round()
        .clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// Start the writer if `SPNDL_PCM_DUMP` is set. If the file can't be created
/// the switch stays off (stderr is the TUI's screen, so nothing is printed).
pub fn from_env() -> Option<DumpTx> {
    let path = std::env::var_os(ENV).filter(|p| !p.is_empty())?;
    spawn(Path::new(&path)).ok()
}

/// Open `path` and start the writer thread.
pub fn spawn(path: &Path) -> std::io::Result<DumpTx> {
    let file = File::create(path)?;
    let mut under = path.as_os_str().to_owned();
    under.push(".underrun");
    let under = PathBuf::from(under);
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("pcm-dump".into())
        .spawn(move || write_loop(rx, BufWriter::new(file), &under))?;
    Ok(DumpTx(tx))
}

fn write_loop(rx: Receiver<Msg>, mut out: BufWriter<File>, under_path: &Path) {
    let mut last_under = None;
    let mut bytes = Vec::new();
    // Block for the next message, then drain what's queued and flush, so the
    // file is complete whenever the callback goes quiet.
    while let Ok(first) = rx.recv() {
        let mut under = first.1;
        let mut msg = Some(first);
        while let Some((samples, u)) = msg {
            under = u;
            bytes.clear();
            bytes.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
            if out.write_all(&bytes).is_err() {
                return;
            }
            msg = rx.try_recv().ok();
        }
        if out.flush().is_err() {
            return;
        }
        if last_under != Some(under) {
            last_under = Some(under);
            let _ = std::fs::write(under_path, format!("{under}\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s16_conversion_rounds_and_clamps() {
        assert_eq!(to_s16(0.0), 0);
        assert_eq!(to_s16(0.5), 16384);
        assert_eq!(to_s16(-1.0), -32768);
        assert_eq!(to_s16(1.0), 32767);
        assert_eq!(to_s16(3.0 / 32768.0 + 0.4 / 32768.0), 3);
        assert_eq!(to_s16(-2.6 / 32768.0), -3);
    }

    #[test]
    fn writer_writes_s16le_and_underrun() {
        let dir = std::env::temp_dir().join(format!("spndl-dump-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.raw");
        let tx = spawn(&path).unwrap();
        tx.send(vec![1, -2], 0);
        tx.send(vec![256, i16::MIN], 7);
        drop(tx);
        // The writer exits once the channel closes; wait for the file.
        let want = [1u8, 0, 0xfe, 0xff, 0, 1, 0, 0x80];
        let mut ok = false;
        for _ in 0..200 {
            if std::fs::read(&path).ok().as_deref() == Some(&want[..])
                && std::fs::read_to_string(dir.join("out.raw.underrun")).ok() == Some("7\n".into())
            {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "dump file not written as expected");
    }
}
