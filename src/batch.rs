/// converts many files, several at the same time.
use crate::awake::Awake;
use crate::convert::{self, Source, Stopped};

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub type Stopper = Arc<AtomicBool>;

pub struct Job {
    /// The row in the window, and what to make.
    pub files: Vec<(usize, Source)>,
    pub kbps: u32,
    pub replace: bool,
}

#[derive(Debug)]
pub enum FileEvent {
    /// Looking for damage in the FLAC of a whole album.
    Checking,
    /// The finished part, from 0 to 1.
    Progress(f32),
    Done,
    Failed(String),
    Stopped,
}

/// Returns when all files are finished, or soon after `stop` is set.
pub fn run(job: &Job, stop: &Stopper, send: impl Fn(usize, FileEvent) + Sync) {
    let _awake = Awake::new();

    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(job.files.len());

    // each album is checked once, before its first track. None means that it is fine or was stopped
    let checks: HashMap<&PathBuf, OnceLock<Option<String>>> = job
        .files
        .iter()
        .filter(|(_, source)| source.track.is_some())
        .map(|(_, source)| (&source.flac, OnceLock::new()))
        .collect();

    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let Some((row, source)) = job.files.get(next.fetch_add(1, Ordering::Relaxed))
                    else {
                        break;
                    };

                    let mut shown = 0;
                    let progress = |part: f32| {
                        // the window has no use for smaller steps
                        let percent = (part * 100.0) as u32;
                        if percent > shown {
                            shown = percent;
                            send(*row, FileEvent::Progress(part));
                        }
                    };
                    // a bug that one strange file sets off must not end the others
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        if let Some(check) = checks.get(&source.flac) {
                            send(*row, FileEvent::Checking);
                            // the other tracks of this album wait here until the first is done
                            let problem = check.get_or_init(|| {
                                let error = convert::check(&source.flac, stop).err()?;
                                (!error.is::<Stopped>()).then(|| error.to_string())
                            });
                            if let Some(problem) = problem {
                                return Err(problem.clone().into());
                            }
                        }
                        convert::convert(source, job.kbps, job.replace, stop, progress)
                    }));
                    let event = match result {
                        Ok(Ok(())) => FileEvent::Done,
                        Ok(Err(error)) if error.is::<Stopped>() => FileEvent::Stopped,
                        Ok(Err(error)) => FileEvent::Failed(error.to_string()),
                        Err(_) => FileEvent::Failed("the app could not handle this file".to_string()),
                    };
                    send(*row, event);
                }
            });
        }
    });
}
