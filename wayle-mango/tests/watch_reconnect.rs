//! Watch streams must recover when Mango drops them.
//!
//! A fake Mango closes the first connection of each `watch` subscription after
//! an empty snapshot and serves a populated one to whoever reconnects.

use std::{collections::HashSet, env, error::Error, io, path::Path, process, time::Duration};

use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    process::Command,
    time::{sleep, timeout},
};
use wayle_mango::MangoService;

const TEST_NAME: &str = "watch_streams_reconnect_after_mango_drops_them";
const SOCKET_PATH_ENV: &str = "MANGO_INSTANCE_SIGNATURE";
const CHILD_ENV: &str = "WAYLE_MANGO_RECONNECT_TEST_CHILD";
const DEADLINE: Duration = Duration::from_secs(10);

const EMPTY_FRAME: &str = "{\"clients\":[],\"monitors\":[]}\n";
const CLIENTS_FRAME: &str = concat!(
    r#"{"clients":[{"id":7,"title":"nvim","appid":"foot","monitor":"eDP-1","tags":[1],"#,
    r#""is_urgent":false,"is_focused":true}]}"#,
    "\n"
);
const MONITORS_FRAME: &str = concat!(
    r#"{"monitors":[{"name":"eDP-1","active":true,"x":0,"y":0,"width":1920,"height":1080,"#,
    r#""scale":1,"layout_index":0,"layout_symbol":"T","last_open_surface":"foot","tags":[],"#,
    r#""active_tags":[1],"active_client":{"id":7,"title":"nvim","appid":"foot"},"#,
    r#""keymode":"default","keyboardlayout":"English (US)"}]}"#,
    "\n"
);

/// The service reads the socket path from the environment, and setting that in
/// process is `unsafe`, so the test runs the service in a child of itself.
#[tokio::test]
async fn watch_streams_reconnect_after_mango_drops_them() -> Result<(), Box<dyn Error>> {
    if env::var_os(CHILD_ENV).is_some() {
        return assert_service_recovers().await;
    }

    let socket_path = env::temp_dir().join(format!("wayle-mango-{}.sock", process::id()));
    let listener = UnixListener::bind(&socket_path)?;

    let outcome = tokio::select! {
        served = serve_fake_mango(listener) => served.map(|()| None),
        output = run_child(&socket_path) => output.map(Some),
    };
    std::fs::remove_file(&socket_path)?;

    let output = outcome?.ok_or("fake mango stopped early")?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

async fn run_child(socket_path: &Path) -> io::Result<process::Output> {
    Command::new(env::current_exe()?)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(SOCKET_PATH_ENV, socket_path)
        .kill_on_drop(true)
        .output()
        .await
}

async fn assert_service_recovers() -> Result<(), Box<dyn Error>> {
    let service = MangoService::new().await?;

    let recovered = timeout(DEADLINE, async {
        while service.clients.get().is_empty() || service.monitors.get().is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    assert!(
        recovered.is_ok(),
        "still stale after the drop: {} clients, {} monitors",
        service.clients.get().len(),
        service.monitors.get().len()
    );
    Ok(())
}

async fn serve_fake_mango(listener: UnixListener) -> io::Result<()> {
    let mut dropped = HashSet::new();
    let mut open_streams: Vec<BufReader<UnixStream>> = Vec::new();

    loop {
        let (stream, _) = listener.accept().await?;
        let mut stream = BufReader::new(stream);
        let mut subscription = String::new();
        stream.read_line(&mut subscription).await?;

        let is_first_connection = dropped.insert(subscription.clone());
        if is_first_connection {
            stream.get_mut().write_all(EMPTY_FRAME.as_bytes()).await?;
            continue;
        }

        let frame = if subscription.contains("all-clients") {
            CLIENTS_FRAME
        } else {
            MONITORS_FRAME
        };
        stream.get_mut().write_all(frame.as_bytes()).await?;
        open_streams.push(stream);
    }
}
