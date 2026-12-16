//! Own the backend worker until it has stopped handling profile work, even
//! when terminal I/O fails. An orphaned writer could outlive the profile lock.
use super::{Done, Job, Request, Response, work};
use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

pub(super) struct Shutdown<F: FnOnce()>(Option<F>);
impl<F: FnOnce()> Shutdown<F> {
    pub fn new(callback: F) -> Self {
        Self(Some(callback))
    }
    fn call(&mut self) {
        if let Some(callback) = self.0.take() {
            callback();
        }
    }
}
impl<F: FnOnce()> Drop for Shutdown<F> {
    fn drop(&mut self) {
        self.call();
    }
}

pub(super) struct Worker<F: FnOnce()> {
    request: Option<mpsc::SyncSender<Job>>,
    replies: Option<mpsc::Receiver<Done>>,
    task: Option<thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    cancellation: Option<Arc<AtomicBool>>,
    reused_page: bool,
    shutdown: Shutdown<F>,
}
impl<F: FnOnce()> Worker<F> {
    pub fn start(
        mut backend: impl FnMut(Request) -> Result<Response, String> + Send + 'static,
        shutdown: Shutdown<F>,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        let (out, replies) = mpsc::sync_channel(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let task = thread::Builder::new()
            .name("perch-ui-io".into())
            .spawn(move || {
                for job in rx {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let response = backend(job.req.clone());
                    if stop.load(Ordering::Acquire) || out.send(work(job, response)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            request: Some(tx),
            replies: Some(replies),
            task: Some(task),
            stopping,
            cancellation: None,
            reused_page: false,
            shutdown,
        })
    }

    pub fn send(&mut self, job: Job) -> io::Result<()> {
        self.reused_page = matches!(job.req, Request::List { reuse: true, .. });
        self.cancellation = match &job.req {
            Request::List { cancel, .. }
            | Request::Bulk { cancel, .. }
            | Request::AutoMarkRead { cancel, .. } => Some(cancel.clone()),
            _ => None,
        };
        self.request
            .as_ref()
            .expect("active worker has a sender")
            .send(job)
            .map_err(|_| io::Error::other("UI worker disconnected"))
    }

    pub fn try_recv(&mut self) -> Result<Done, mpsc::TryRecvError> {
        let result = self
            .replies
            .as_ref()
            .expect("active worker has a receiver")
            .try_recv();
        if result.is_ok() {
            self.mark_completed();
        }
        result
    }

    pub fn waiting_for_reused_page(&self) -> bool {
        self.reused_page
    }

    pub fn wait_for_reused_page(&mut self, delay: std::time::Duration) -> io::Result<Option<Done>> {
        debug_assert!(self.reused_page);
        match self
            .replies
            .as_ref()
            .expect("active worker has a receiver")
            .recv_timeout(delay)
        {
            Ok(done) => {
                self.mark_completed();
                Ok(Some(done))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("UI service disconnected"))
            }
        }
    }

    fn mark_completed(&mut self) {
        self.cancellation = None;
        self.reused_page = false;
    }

    pub fn request_shutdown(&mut self) {
        self.shutdown.call();
    }

    pub fn close(&mut self) -> io::Result<()> {
        self.stopping.store(true, Ordering::Release);
        if let Some(active) = self.cancellation.take() {
            active.store(true, Ordering::Release);
        }
        drop(self.request.take());
        drop(self.replies.take()); // Wake a worker blocked on a result send.
        self.shutdown.call();
        if let Some(task) = self.task.take() {
            task.join()
                .map_err(|_| io::Error::other("UI worker failed"))?;
        }
        Ok(())
    }
}
impl<F: FnOnce()> Drop for Worker<F> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn broken_terminal_cancels_after_work_started_and_joins_before_return() {
        fn disconnected(token: Arc<AtomicBool>, finished: Arc<AtomicBool>) -> io::Result<()> {
            let (started, entered) = mpsc::sync_channel(1);
            let (signal, wake) = mpsc::sync_channel(1);
            let seen = token.clone();
            let mut worker = Worker::start(
                move |req| {
                    let Request::List { cancel, .. } = req else {
                        panic!("Expected one active list")
                    };
                    started.send(()).unwrap();
                    wake.recv_timeout(Duration::from_secs(3)).unwrap();
                    assert!(cancel.load(Ordering::Acquire));
                    finished.store(true, Ordering::Release);
                    Ok(Response::Idle)
                },
                Shutdown::new(move || {
                    assert!(seen.load(Ordering::Acquire));
                    signal.send(()).unwrap();
                }),
            )?;
            worker.send(Job {
                req: Request::List {
                    query: String::new(),
                    feed: None,
                    offset: 0,
                    limit: 10,
                    sort: "fetched".into(),
                    descending: true,
                    cancel: token,
                    incremental: false,
                    reuse: false,
                },
                ..Default::default()
            })?;
            entered.recv_timeout(Duration::from_secs(3)).unwrap();
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "Synthetic output failure",
            ))
        }
        let token = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let result = disconnected(token.clone(), finished.clone());
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(token.load(Ordering::Acquire));
        assert!(
            finished.load(Ordering::Acquire),
            "backend must finish before profile owner unwinds"
        );
    }

    #[test]
    fn normal_quit_signals_before_waiting_and_still_drains_accepted_actions() {
        let (entered, started) = mpsc::sync_channel(1);
        let (signal, wake) = mpsc::sync_channel(1);
        let mut attempts = 0;
        let mut worker = Worker::start(
            move |_| {
                attempts += 1;
                if attempts == 1 {
                    entered.send(()).unwrap();
                    wake.recv_timeout(Duration::from_secs(3)).unwrap();
                }
                Ok(Response::Message(attempts.to_string()))
            },
            Shutdown::new(move || signal.send(()).unwrap()),
        )
        .unwrap();
        worker.send(Job::default()).unwrap();
        started.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.request_shutdown();
        worker.send(Job::default()).unwrap();
        for n in 1..=2 {
            let done = worker
                .replies
                .as_ref()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            assert!(matches!(done.result,Ok(Response::Message(s)) if s==n.to_string()));
        }
        worker.close().unwrap();
    }

    #[test]
    fn waits_on_worker_reply_only_for_a_dispatched_reused_page() {
        let mut worker = Worker::start(|_| Ok(Response::Idle), Shutdown::new(|| {})).unwrap();
        let list = |reuse| Job {
            req: Request::List {
                query: String::new(),
                feed: None,
                offset: 150,
                limit: 150,
                sort: "fetched".into(),
                descending: true,
                cancel: Default::default(),
                incremental: false,
                reuse,
            },
            ..Default::default()
        };
        worker.send(list(false)).unwrap();
        assert!(!worker.waiting_for_reused_page());
        worker
            .replies
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        worker.send(list(true)).unwrap();
        assert!(worker.waiting_for_reused_page());
        assert!(
            worker
                .wait_for_reused_page(Duration::from_secs(3))
                .unwrap()
                .is_some()
        );
        assert!(!worker.waiting_for_reused_page());
        worker.send(Job::default()).unwrap();
        assert!(!worker.waiting_for_reused_page());
        worker.close().unwrap();
    }

    #[test]
    fn closing_with_a_full_response_channel_joins_instead_of_waiting_on_send() {
        let (entered, attempts) = mpsc::sync_channel(2);
        let mut work = Worker::start(
            move |_| {
                entered.send(()).unwrap();
                Ok(Response::Idle)
            },
            Shutdown::new(|| {}),
        )
        .unwrap();
        work.send(Job::default()).unwrap();
        attempts.recv_timeout(Duration::from_secs(3)).unwrap();
        work.send(Job::default()).unwrap();
        attempts.recv_timeout(Duration::from_secs(3)).unwrap();
        work.close().unwrap();
    }
}
