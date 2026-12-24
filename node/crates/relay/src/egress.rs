//! The frames a node sends without being asked: `node_stats` and `node_profile` (RFC 0001
//! §10.2 tier 0), and the owner's controls over them (RFC 0002 §10).
//!
//! What goes in them is computed elsewhere, behind [`ProfileSource`]: this crate does not
//! count files or compute centroids. Scheduling is the Python client's: on every connect,
//! then whenever the frame changed, checked once a [`STATS_INTERVAL`]; each connection
//! starts afresh. A frame the contract would refuse (too many bands, a centroid of another
//! dimension, ...) is not sent.
//!
//! **Owner controls** ([`EgressControls`]). Each frame can be turned off. The Python client
//! has no such switch (the contract says the owner can turn `node_stats` off, but nothing
//! implements it); this one does. While a frame is off, the node sends its empty form once
//! per connection (`node_stats` with no bands; `node_profile` with no bands, which the
//! contract defines as "nothing to say"), so the copy the cloud keeps from earlier is
//! replaced rather than left to route on, and then nothing more until it is turned back on.
//!
//! A third switch, `log_watch`, is the other way round: off until the owner turns it on. While
//! it is off `watch_start` is ignored; turning it off ends a watch in progress (RFC 0002 §10).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::frames::NodeStats;
use crate::routing::ProfileFrame;
pub use crate::routing::RoutingConfig;

/// How often the frames are recomputed (and sent if they changed).
pub const STATS_INTERVAL: Duration = Duration::from_secs(60);

/// What the node says about itself, computed on the PC. The methods may block: they run on
/// a blocking thread.
pub trait ProfileSource: Send + Sync + 'static {
    /// The current `node_stats`.
    fn stats(&self) -> Result<NodeStats, String>;
    /// The current `node_profile`, or `None` while the node has none. A v3 frame only when
    /// `req.routing` is `Some`; the Bloom filters only when `req.bloom`.
    fn profile(&self, req: &ProfileRequest) -> Result<Option<ProfileFrame>, String>;
    /// The embedding model and dimension, for the empty profile sent while profiles are
    /// off; `None` if there is no model yet (then nothing is sent).
    fn profile_model(&self) -> Option<(String, i64)>;
}

/// What a profile is asked to contain on this connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRequest {
    /// The routing key the cloud sent on this connection, if any. `None`: build the v2 frame.
    pub routing: Option<RoutingConfig>,
    /// The owner allows the Bloom filters (term and file-name) in the frame.
    pub bloom: bool,
}

/// Which unasked frames the owner allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Egress {
    /// Send `node_stats`.
    pub stats: bool,
    /// Send `node_profile`.
    pub profile: bool,
    /// Include the Bloom filters in `node_profile` v3.
    pub bloom: bool,
    /// Let an admin watch the node's log (`watch_start` is obeyed). Unlike the frames above
    /// this is off until the owner turns it on (RFC 0002 §10).
    pub log_watch: bool,
}

impl Default for Egress {
    /// Stats, profile and Bloom filters on (the owner's decision, RFC 0002 §12.1); log
    /// watching off.
    fn default() -> Self {
        Egress { stats: true, profile: true, bloom: true, log_watch: false }
    }
}

/// The owner's switches. Cheap to clone; a change takes effect on the live connection.
#[derive(Debug, Clone)]
pub struct EgressControls {
    tx: Arc<watch::Sender<Egress>>,
}

impl Default for EgressControls {
    fn default() -> Self {
        EgressControls::new(Egress::default())
    }
}

impl EgressControls {
    /// Controls starting at `initial`.
    pub fn new(initial: Egress) -> Self {
        EgressControls { tx: Arc::new(watch::channel(initial).0) }
    }

    /// The current setting.
    pub fn get(&self) -> Egress {
        *self.tx.borrow()
    }

    /// Change the setting.
    pub fn set(&self, egress: Egress) {
        self.tx.send_replace(egress);
    }

    /// Turn `node_stats` on or off.
    pub fn set_stats(&self, on: bool) {
        self.tx.send_modify(|e| e.stats = on);
    }

    /// Turn `node_profile` on or off.
    pub fn set_profile(&self, on: bool) {
        self.tx.send_modify(|e| e.profile = on);
    }

    /// Turn the Bloom filters in `node_profile` v3 on or off.
    pub fn set_bloom(&self, on: bool) {
        self.tx.send_modify(|e| e.bloom = on);
    }

    /// Allow or refuse watching the node's log. Turning it off ends a watch in progress.
    pub fn set_log_watch(&self, on: bool) {
        self.tx.send_modify(|e| e.log_watch = on);
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Egress> {
        self.tx.subscribe()
    }
}

/// Which frame a loop sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Stats,
    Profile,
}

/// The frame to send now, as JSON: `Ok(None)` when there is nothing to send.
fn compute(
    source: &dyn ProfileSource,
    kind: Kind,
    setting: Egress,
    routing: &Option<RoutingConfig>,
) -> Result<Option<String>, String> {
    match kind {
        Kind::Stats => {
            if setting.stats {
                let stats = source.stats()?;
                stats.check().map_err(|e| e.0)?;
                serde_json::to_string(&stats).map(Some).map_err(|e| e.to_string())
            } else {
                serde_json::to_string(&NodeStats::new(Vec::new())).map(Some).map_err(|e| e.to_string())
            }
        }
        Kind::Profile => {
            let frame = if setting.profile {
                let req = ProfileRequest { routing: routing.clone(), bloom: setting.bloom };
                let Some(frame) = source.profile(&req)? else { return Ok(None) };
                if matches!(frame, ProfileFrame::V3(_)) && routing.is_none() {
                    return Err("the profile source returned a v3 profile without a routing key".into());
                }
                frame
            } else {
                let Some((model, dimension)) = source.profile_model() else { return Ok(None) };
                let version = routing.as_ref().map_or(2, |r| r.profile_version);
                ProfileFrame::empty(version, model, dimension)
            };
            frame.check().map_err(|e| e.0)?;
            frame.to_json().map(Some)
        }
    }
}

/// One connection's loop for one frame kind: send on connect, then when it changed, at most
/// once an `interval`, and at once when the owner flips the switch. Ends when the
/// connection's outbound channel closes.
pub(crate) async fn frame_loop(
    source: Arc<dyn ProfileSource>,
    kind: Kind,
    mut controls: watch::Receiver<Egress>,
    mut routing: Option<watch::Receiver<Option<RoutingConfig>>>,
    out: mpsc::Sender<String>,
    interval: Duration,
) {
    let mut last: Option<String> = None;
    loop {
        let setting = *controls.borrow_and_update();
        let current = routing.as_mut().and_then(|r| r.borrow_and_update().clone());
        let src = source.clone();
        match tokio::task::spawn_blocking(move || compute(src.as_ref(), kind, setting, &current)).await {
            Ok(Ok(Some(frame))) if last.as_ref() != Some(&frame) => {
                if out.send(frame.clone()).await.is_err() {
                    return;
                }
                last = Some(frame);
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                tracing::warn!(?kind, error = %e, "relay: could not build a routing frame; the next interval tries again")
            }
            Err(_) => tracing::warn!(?kind, "relay: building a routing frame panicked"),
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            changed = controls.changed() => if changed.is_err() { return },
            changed = async {
                match routing.as_mut() {
                    Some(r) => r.changed().await,
                    None => std::future::pending().await,
                }
            } => if changed.is_err() { routing = None },
            _ = out.closed() => return,
        }
    }
}
