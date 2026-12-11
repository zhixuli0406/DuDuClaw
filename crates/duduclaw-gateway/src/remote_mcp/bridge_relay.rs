//! The runtime-side bridge is only a byte relay in member mode. It never
//! receives the gateway child's capability or upstream authorization header.
use duduclaw_core::run_credential::{self, ipc, RunCredential};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use serde_json::{Value, json};

pub(super) async fn relay<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    agent: &str, server: &str, mut input: R, mut output: W,
) -> i32 {
    match relay_inner(agent, server, &mut input, &mut output).await {
        Ok(()) => 0,
        Err(_) => 2,
    }
}
async fn relay_inner<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    agent: &str, server: &str, input: &mut R, output: &mut W,
) -> Result<(), ()> {
    let proof = std::env::var(run_credential::ENV_RUN_CREDENTIAL).ok().and_then(RunCredential::parse).ok_or(())?;
    let endpoint = std::env::var(run_credential::ENV_IDENTITY_ENDPOINT).map_err(|_| ())?;
    let pin = std::env::var(run_credential::ENV_IDENTITY_SERVER).map_err(|_| ())?;
    let (mut stream, _peer) = tokio::time::timeout(ipc::TIMEOUT, ipc::connect_pinned(&endpoint, &pin))
        .await.map_err(|_| ())?.map_err(|_| ())?;
    let mut request = json!({"version":1,"operation":crate::run_identity::bridge::SPAWN_ROUTE,
        "credential":proof.expose(),"agent":agent,"server":server});
    let sent = tokio::time::timeout(ipc::TIMEOUT, ipc::write_frame(&mut stream, &request, ipc::MAX_REQUEST)).await;
    if let Some(Value::String(secret)) = request.get_mut("credential") { zeroize::Zeroize::zeroize(secret); }
    drop(proof);
    if !matches!(sent, Ok(Ok(()))) { return Err(()); }
    let response = tokio::time::timeout(std::time::Duration::from_secs(10), ipc::read_frame(&mut stream, ipc::MAX_RESPONSE))
        .await.map_err(|_| ())?.map_err(|_| ())?;
    if response["active"] != true { return Err(()); }
    let (mut read, mut write) = tokio::io::split(stream);
    tokio::select! {
        result = tokio::io::copy(input, &mut write) => { result.map_err(|_| ())?; },
        result = tokio::io::copy(&mut read, &mut *output) => { result.map_err(|_| ())?; },
    }
    output.flush().await.map_err(|_| ())
}
