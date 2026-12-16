//! Opt-in local timing of the event path, not terminal presentation.
//! Record only numeric durations and fixed event classes, bounded in memory.
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::PathBuf,
    time::Instant,
};

#[derive(Clone, Copy)]
pub(crate) struct Input {
    pub kind: &'static str,
    pub poll_start: Instant,
    pub ready: Instant,
    pub read: Instant,
    pub decided: Instant,
    pub applied: Instant,
    pub list_generation: Option<u64>,
}
#[derive(Clone, Copy)]
struct Sample {
    index: u64,
    frame: u64,
    input: Input,
    draw: Instant,
    rendered: Instant,
    flushed: Instant,
    stage: &'static str,
}
pub(crate) struct Trace {
    file: PathBuf,
    pending: Vec<(u64, Input)>,
    settling: Option<(u64, Input)>,
    samples: Vec<Sample>,
    serial: u64,
    frame: u64,
}

impl Trace {
    const MAX_SAMPLES: usize = 16_384;

    pub fn open() -> Option<Self> {
        std::env::var_os("PERCH_TUI_TIMINGS")
            .filter(|v| !v.is_empty())
            .map(|file| Self {
                file: file.into(),
                pending: Vec::new(),
                settling: None,
                samples: Vec::new(),
                serial: 0,
                frame: 0,
            })
    }
    pub fn input(&mut self, event: Input) {
        if self.samples.len() >= Self::MAX_SAMPLES || self.pending.len() >= 32 {
            return;
        }
        self.serial += 1;
        self.pending.push((self.serial, event));
    }
    pub fn painted(
        &mut self,
        draw: Instant,
        rendered: Instant,
        flushed: Instant,
        list_generation: u64,
        fetching: bool,
    ) {
        self.frame += 1;
        if let Some((index, input)) = self.settling.take()
            && input.list_generation == Some(list_generation)
        {
            if fetching {
                self.settling = Some((index, input));
            } else if self.samples.len() < Self::MAX_SAMPLES {
                self.samples.push(Sample {
                    index,
                    frame: self.frame,
                    input,
                    draw,
                    rendered,
                    flushed,
                    stage: "settled",
                });
            }
        }
        for (index, input) in self.pending.drain(..) {
            if self.samples.len() >= Self::MAX_SAMPLES {
                break;
            }
            self.samples.push(Sample {
                index,
                frame: self.frame,
                input,
                draw,
                rendered,
                flushed,
                stage: "feedback",
            });
            if fetching && input.list_generation == Some(list_generation) {
                self.settling = Some((index, input));
            }
        }
    }
    pub fn write(&self) -> io::Result<()> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.file)?;
        let mut out = io::BufWriter::new(file);
        writeln!(
            out,
            "seq	frame	kind	poll_ns	read_ns	decide_ns	apply_ns	queue_ns	draw_ns	flush_ns	stage"
        )?;
        let elapsed = |a: Instant, b: Instant| b.saturating_duration_since(a).as_nanos();
        for s in &self.samples {
            let i = s.input;
            writeln!(
                out,
                "{}	{}	{}	{}	{}	{}	{}	{}	{}	{}	{}",
                s.index,
                s.frame,
                i.kind,
                elapsed(i.poll_start, i.ready),
                elapsed(i.ready, i.read),
                elapsed(i.read, i.decided),
                elapsed(i.decided, i.applied),
                elapsed(i.applied, s.draw),
                elapsed(s.draw, s.rendered),
                elapsed(s.rendered, s.flushed),
                s.stage
            )?;
        }
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn trace_stages_are_reconstructable_and_never_overwrite_existing_path() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("timings.tsv");
        let mut t = Trace {
            file: file.clone(),
            pending: vec![],
            settling: None,
            samples: vec![],
            serial: 0,
            frame: 0,
        };
        let begin = Instant::now();
        let at = |us| begin + Duration::from_micros(us);
        t.input(Input {
            kind: "key",
            poll_start: at(0),
            ready: at(10),
            read: at(12),
            decided: at(15),
            applied: at(20),
            list_generation: Some(42),
        });
        t.painted(at(25), at(28), at(31), 42, true);
        t.painted(at(55), at(65), at(75), 42, false);
        t.write().unwrap();
        let s = std::fs::read_to_string(file).unwrap();
        assert_eq!(s.lines().count(), 3);
        assert!(s.contains("1\t1\tkey\t10000\t2000\t3000\t5000\t5000\t3000\t3000\tfeedback"));
        assert!(s.contains("1\t2\tkey\t10000\t2000\t3000\t5000\t35000\t10000\t10000\tsettled"));
        assert_eq!(t.write().unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    }
}
