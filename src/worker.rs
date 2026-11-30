use crate::manager::{Manager, Opened, Request, Row};
use anyhow::Result;
use std::{sync::mpsc, thread, time::Duration};
pub enum Update {
    Rows(Result<Vec<Row>>),
    Open(Result<Opened>),
}

pub fn start(manager: Manager) -> (mpsc::Sender<Request>, mpsc::Receiver<Update>) {
    let (tx, rx) = mpsc::sync_channel(2);
    let (request, actions) = mpsc::channel::<Request>();
    thread::spawn(move || {
        loop {
            // While attached, the manager doesn't consume snapshots.
            if let Err(mpsc::TrySendError::Disconnected(_)) =
                tx.try_send(Update::Rows(manager.rows()))
            {
                break;
            }
            match actions.recv_timeout(Duration::from_secs(2)) {
                Ok(action) => {
                    let opened = manager.open(action);
                    if tx.send(Update::Rows(manager.rows())).is_err()
                        || tx.send(Update::Open(opened)).is_err()
                    {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (request, rx)
}
