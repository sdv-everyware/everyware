// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//      http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! AudienceServiceBundle: the hall of a talk as lights of the house. It reads from the owner's
//! server which phones are online and publishes them on the topic `audience`
//! (catalog/audience.proto, catalog/everyware.vsidl); it tells the server night or day when the
//! scene Good night or Good morning begins, which the topic `automations-started` says.
//! The server's address and its secret come from a file in the bundle's directory. Without the
//! file the bundle does nothing but look for it: the house has no audience. README.md has the
//! server's side and the security.
//!
//! The shape is the service bundle vsidlc generates (`vsidlc --services`): a `ServiceBundle`
//! with `SdvComms`, a current-thread runtime, `sdv_main` with the bundle's publisher and its
//! subscription. This file only passes things on; the rest is in the client crate (client/), which
//! has the host test.

use everyware_audience_client::config::{Config, FILE};
use everyware_audience_client::hall::{before_the_server, offline};
use everyware_audience_client::link::{follow, tell, Times, Wish};
use everyware_audience_client::scenes::mode_of;
use everyware_bundle_store::Store;
use everyware_catalog::audience::Audience;
use everyware_catalog::automations::AutomationStarted;
use futures_util::stream::StreamExt;
use log::{error, info, warn};
use sdv::mw::{clientlib, Availability, Communicate, Publisher, SdvComms, SubscribeOptions};
use sdv::status::{SdvResult, SdvStatus, SdvStatusCode};
use sdv_mw_rs_com_everyware_audience_service_bundle::{AudienceServiceBundle as Bundle, PublisherDescriptors, SubscriberDescriptors};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{sleep, Instant};
use tokio_util::sync::CancellationToken;

/// How often the configuration is looked for while there is none.
const LOOK: Duration = Duration::from_secs(10);
/// Messages come at least this far apart, whatever the server sends: a screen draws each.
const APART: Duration = Duration::from_millis(200);
/// The automations' topic ended, or a message did not go out: tried again after this.
const AGAIN: Duration = Duration::from_secs(5);

sdv::lifecycle::register_service_bundle!(AudienceServiceBundle);

struct AudienceServiceBundle {
    cancellation_token: Option<CancellationToken>,
    context: ContextRef,
}

impl ServiceBundle for AudienceServiceBundle {
    fn new(context: ContextRef) -> Self {
        if let Err(err) = sdv::tracing::try_init_tracing() {
            warn!("Failed to init service bundles tracing: {err}");
        }
        Self { cancellation_token: None, context }
    }

    fn on_start(&mut self) {
        // The runner has set up the logger already, with log_tag from the bundle manifest.
        let context = self.context;
        let cancellation_token = CancellationToken::new();
        self.cancellation_token = Some(cancellation_token.clone());
        let Ok(runtime) =
            tokio::runtime::Builder::new_current_thread().enable_time().enable_io().build()
        else {
            panic!("Failed to start the runtime!");
        };
        let _ = std::thread::spawn(move || {
            runtime.block_on(async move {
                let fqin = context.get_self_fqin();
                let store = Store::new(fqin.get_sdv_package_name(), fqin.get_service_bundle_name());
                let comms = Arc::new(SdvComms { context });
                let res = tokio::select! {
                    res = sdv_main(comms, store) => res,
                    () = cancellation_token.cancelled() => Err(SdvStatus::new(SdvStatusCode::Cancelled)),
                };
                error!("Service bundle loop stopped: {res:?}.");
            });
            drop(runtime);
        });
    }

    fn on_stop(&mut self) {
        self.cancellation_token.as_mut().expect("Must have been created on_start").cancel();
        self.cancellation_token = None;
    }
}

async fn sdv_main(comms: Arc<dyn Communicate>, store: Store) -> SdvResult<()> {
    info!("Starting service bundle 'AudienceServiceBundle'");
    let _service_bundle = match Bundle::builder().set_comms(comms.clone()).build().await {
        Ok(service) => service,
        Err(e) => {
            error!("Failed to build service bundle: {e}");
            return Err(SdvStatus::with_message(SdvStatusCode::Internal, e.to_string()));
        }
    };
    let publisher = clientlib::create_publisher(comms.as_ref(), PublisherDescriptors::<Audience>::AUDIENCE).await.map_err(|e| {
        error!("Failed to create publisher Audience#audience: {e:?}");
        e
    })?;
    // plain http to this machine is for a build that is being worked on
    let local_http = property::get("ro.debuggable").as_deref() == Some("1");
    let config = Config::read(&store, local_http);
    let (hall_tx, hall) = watch::channel(before_the_server(&config));
    let (wishes_tx, wishes) = watch::channel(None);
    let server = async {
        let config = configured(config, &store, local_http).await;
        hall_tx.send_replace(offline());
        // the bundle is these three with the publisher; none of them ends
        tokio::join!(
            follow(config.clone(), hall_tx, wishes_tx.clone(), Times::default()),
            tell(config, wishes, Times::default()),
            follow_scenes(comms, wishes_tx),
        );
    };
    tokio::join!(publish(publisher, hall), server);
    Ok(())
}

/// The owner's configuration: the one `read` at the start, else as soon as there is a good one.
async fn configured(mut read: Result<Option<Config>, String>, store: &Store, local_http: bool) -> Config {
    let mut said = None;
    loop {
        let missing = match read {
            Ok(Some(config)) => {
                info!("{FILE}: a server{}", if config.server.is_https() { "" } else { " on this machine, plain http" });
                return config;
            }
            Ok(None) => format!("no {FILE}: no audience"),
            Err(why) => format!("{FILE}: {why}: no audience"),
        };
        if said.as_ref() != Some(&missing) {
            info!("{missing}");
            said = Some(missing);
        }
        sleep(LOOK).await;
        read = Config::read(store, local_http);
    }
}

/// The hall as it is now, on every change.
async fn publish(publisher: Publisher<Audience>, mut hall: watch::Receiver<Audience>) {
    loop {
        let now = hall.borrow_and_update().clone();
        if let Err(e) = publisher.publish(&now) {
            error!("Failed to publish on Audience#audience: {e:?}");
            sleep(AGAIN).await;
            continue;
        }
        sleep(APART).await;
        if hall.changed().await.is_err() {
            // no server any more: the runtime is going
            return std::future::pending().await;
        }
    }
}

/// The scenes that begin; looked for again when the stream ends.
async fn follow_scenes(comms: Arc<dyn Communicate>, wishes: watch::Sender<Option<Wish>>) {
    let descriptor = SubscriberDescriptors::<AutomationStarted>::AUTOMATIONS_STARTED;
    // no read_on_subscribe: a scene from before is not one that begins
    let from_now = match SubscribeOptions::builder().read_on_subscribe(false).build() {
        Ok(from_now) => from_now,
        Err(e) => return error!("no options for a subscription: {e:?}"),
    };
    loop {
        match clientlib::create_registration_event_stream(comms.as_ref(), descriptor).await {
            Ok(mut events) => while events.next().await == Some(Availability::Unavailable) {},
            Err(e) => error!("unable to wait for AutomationStarted#automations-started: {e:?}"),
        }
        match clientlib::create_observer(comms.as_ref(), descriptor, &from_now).await {
            Ok(mut observer) => {
                info!("subscribed to AutomationStarted#automations-started");
                while let Some(message) = observer.next().await {
                    match message {
                        Ok(starts) => {
                            for started in starts {
                                if let Some(mode) = mode_of(&started) {
                                    info!("a scene begins: {mode:?}");
                                    wishes.send_replace(Some(Wish { mode, at: Instant::now() }));
                                }
                            }
                        }
                        Err(e) => error!("Error receiving message on AutomationStarted#automations-started: {e:?}"),
                    }
                }
                warn!("the automations' stream ended");
            }
            Err(e) => error!("Failed to create observer AutomationStarted#automations-started: {e:?}"),
        }
        sleep(AGAIN).await;
    }
}

/// bionic's system properties: rustutils has no system_properties in an APEX's variant.
mod property {
    use std::ffi::{c_char, c_int, CStr, CString};

    /// PROP_VALUE_MAX of <sys/system_properties.h>.
    const VALUE_MAX: usize = 92;

    unsafe extern "C" {
        fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
    }

    pub fn get(name: &str) -> Option<String> {
        let name = CString::new(name).ok()?;
        let mut value = [0 as c_char; VALUE_MAX];
        // SAFETY: name is NUL terminated, value has room for PROP_VALUE_MAX bytes.
        unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr()) };
        // SAFETY: bionic writes a NUL terminated string into value.
        Some(unsafe { CStr::from_ptr(value.as_ptr()) }.to_string_lossy().into_owned())
    }
}
