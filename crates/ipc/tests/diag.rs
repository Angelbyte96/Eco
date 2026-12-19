//! TEMPORARY diagnostic for the Windows hang in toggle_status_and_quit_over_the_socket.
//! Removed before delivery.

use std::time::Instant;

use eco_ipc::{IpcError, Reply, Request, Server, connect, request};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn step(start: Instant, round: usize, label: &str) {
    eprintln!(
        "[diag r{round} +{:>6} ms] {label}",
        start.elapsed().as_millis()
    );
}

#[test]
fn toggle_sequence_with_markers() -> TestResult {
    for round in 0..20 {
        let start = Instant::now();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("eco.sock");
        step(start, round, "bind");
        let handle = Server::bind(&path)?.serve(|request| match request {
            Request::Quit => Reply::Ack {
                state: "idle".into(),
            },
            _ => Reply::Status {
                state: "idle".into(),
                detail: None,
            },
        })?;
        for n in 0..4 {
            step(start, round, &format!("request {n} connect+send+read"));
            request(&path, &Request::Status)?;
            step(start, round, &format!("request {n} done"));
        }
        step(start, round, "quit");
        request(&path, &Request::Quit)?;
        step(start, round, "join");
        handle.join()?;
        step(start, round, "connect after quit");
        let after = connect(&path);
        step(
            start,
            round,
            &format!("connect after quit -> ok={}", after.is_ok()),
        );
        assert!(matches!(after, Err(IpcError::Connect { .. })));
    }
    Ok(())
}
