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

//! AutomationsServiceBundle: what the house does by itself. It keeps the scenes, the rules, the
//! presence and the activity log in its own directory and publishes them on the topic
//! `automations`, and what begins on `automations-started` (catalog/automations.proto,
//! catalog/everyware.vsidl); it looks at the clock and
//! at the Matter devices, and what is due it does through the MatterService, as the screen does.
//! The screen runs a scene, sets the presence and edits the rules through the AutomationsService
//! (catalog/automations_service.proto), which only the screen's bridge may call. README.md has
//! the triggers and their limits.
//!
//! The shape is the service bundle vsidlc generates (`vsidlc --services`): a `ServiceBundle`
//! with `SdvComms`, a current-thread runtime, `sdv_main` with the bundle's publisher, its
//! subscriptions and its RPC server. This file only passes things on: one loop owns the house
//! (`handle_house`), a second one sends the commands (`handle_runs`). Every decision is in the
//! engine crate (engine/), which has the host test.

use com_everyware_matter_service_rpc::Client as MatterClient;
use everyware_automations_engine::caller_allowed;
use everyware_automations_engine::house::{House, Run};
use everyware_automations_engine::triggers::Now;
use everyware_bundle_store::Store;
use everyware_catalog::automations::{AutomationStarted, AutomationTarget, Automations};
use everyware_catalog::automations_service::{
    AutomationsCreateRule, AutomationsDeleteRule, AutomationsResult, AutomationsRunScene, AutomationsSetPresence, AutomationsSetRuleEnabled, AutomationsUpdateRule,
};
use everyware_catalog::matter::MatterDevices;
use everyware_catalog::matter_service::matter_command::Command;
use everyware_catalog::matter_service::MatterResult;
use futures_util::stream::StreamExt;
use log::{debug, error, info, warn};
use sdv::comms::id::ServiceFqin;
use sdv::mw::{clientlib, Availability, Communicate, Publisher, SdvComms, SubscribeOptions};
use sdv::status::{SdvResult, SdvStatus, SdvStatusCode};
use sdv_mw_rs_com_everyware_automations_service_bundle::{AutomationsServiceBundle as Bundle, ClientDescriptors, PublisherDescriptors, SubscriberDescriptors};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval, sleep, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

/// How often the clock is looked at: a rule for a time runs this late at most.
const TICK: Duration = Duration::from_secs(5);
/// Requests of the screen waiting for the loop, at most: it answers each at once.
const ASKED_QUEUED: usize = 8;
/// Scenes and rules waiting for the devices, at most; one over it is in the log as failed.
const RUNS_QUEUED: usize = 8;
/// The deadline of a command: the Matter bundle answers one within its 20 s.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);
/// How many seconds a run waits for the Matter service: after a start its devices come first.
const SERVICE_WAIT: u32 = 30;
/// The devices' topic ended (the Matter bundle went), or no client of its service: tried again
/// after this.
const AGAIN: Duration = Duration::from_secs(5);

/// What the screen asks of the house.
enum Ask {
    RunScene(AutomationsRunScene),
    SetPresence(AutomationsSetPresence),
    SetRuleEnabled(AutomationsSetRuleEnabled),
    CreateRule(AutomationsCreateRule),
    UpdateRule(AutomationsUpdateRule),
    DeleteRule(AutomationsDeleteRule),
}

type Asked = (Ask, oneshot::Sender<AutomationsResult>);
/// A run that is over, and the devices whose command failed.
type Done = (Run, Vec<AutomationTarget>);

sdv::lifecycle::register_service_bundle!(AutomationsServiceBundle);

struct AutomationsServiceBundle {
    cancellation_token: Option<CancellationToken>,
    context: ContextRef,
}

impl ServiceBundle for AutomationsServiceBundle {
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
    info!("Starting service bundle 'AutomationsServiceBundle'");
    let (asked_tx, asked) = mpsc::channel(ASKED_QUEUED);
    let rpc = Arc::new(AutomationsServiceRpc { asked: asked_tx });
    let _service_bundle = match Bundle::builder().set_comms(comms.clone()).set_server_automations(rpc).build().await {
        Ok(service) => service,
        Err(e) => {
            error!("Failed to build service bundle: {e}");
            return Err(SdvStatus::with_message(SdvStatusCode::Internal, e.to_string()));
        }
    };
    let publisher = clientlib::create_publisher(comms.as_ref(), PublisherDescriptors::<Automations>::AUTOMATIONS).await.map_err(|e| {
        error!("Failed to create publisher Automations#automations: {e:?}");
        e
    })?;
    let starts = clientlib::create_publisher(comms.as_ref(), PublisherDescriptors::<AutomationStarted>::AUTOMATIONS_STARTED).await.map_err(|e| {
        error!("Failed to create publisher AutomationStarted#automations-started: {e:?}");
        e
    })?;
    info!("serving AutomationsService on the channel automations");

    let matter = Arc::new(OnceLock::new());
    // the state of now counts, not every step to it: the last report waits, no more
    let (devices_tx, devices) = mpsc::channel(1);
    let (runs_tx, runs) = mpsc::channel(RUNS_QUEUED);
    let (done_tx, done) = mpsc::unbounded_channel();
    let house = House::open(store, everyware_house::HOME);
    // the bundle is these four; none of them ends
    tokio::join!(
        find_matter(comms.clone(), matter.clone()),
        follow_devices(comms, devices_tx),
        handle_runs(runs, matter, done_tx),
        handle_house(house, publisher, starts, asked, devices, runs_tx, done),
    );
    Ok(())
}

/// The time: the system's clock with the house's time zone (`persist.sys.timezone`, which
/// bionic's localtime_r reads each time), and a clock that only goes on.
fn now(start: Instant) -> Now {
    let unix = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    // SAFETY: tm is plain data (a null tm_zone is valid), and localtime_r writes only into the
    // one we own, from the time we own.
    let offset_s = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let t = unix as libc::time_t;
        if libc::localtime_r(&t, &mut tm).is_null() { 0 } else { tm.tm_gmtoff as i64 }
    };
    Now { unix, offset_s, up_s: start.elapsed().as_secs() }
}

/// The house: every input goes through here, one after the other, and what changed goes out.
async fn handle_house(
    mut house: House,
    publisher: Publisher<Automations>,
    starts: Publisher<AutomationStarted>,
    mut asked: mpsc::Receiver<Asked>,
    mut devices: mpsc::Receiver<MatterDevices>,
    runs: mpsc::Sender<Run>,
    mut done: mpsc::UnboundedReceiver<Done>,
) {
    let start = Instant::now();
    let mut tick = interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut published = None;
    loop {
        if published.as_ref() != Some(house.state()) {
            match publisher.publish(house.state()) {
                Ok(()) => published = Some(house.state().clone()),
                // the next look at the clock tries again
                Err(e) => error!("Failed to publish on Automations#automations: {e:?}"),
            }
        }
        let due = tokio::select! {
            _ = tick.tick() => house.tick(now(start)),
            Some(devices) = devices.recv() => house.report(devices, now(start)),
            Some((run, failed)) = done.recv() => {
                house.done(run, failed);
                Vec::new()
            }
            Some((ask, answer)) = asked.recv() => {
                let (result, due) = match answer_to(&mut house, ask, now(start)) {
                    Ok((id, due)) => (ok(id), due),
                    Err(why) => {
                        warn!("a request refused: {why}");
                        (failed(why), Vec::new())
                    }
                };
                // the screen may have given up
                let _ = answer.send(result);
                due
            }
        };
        for run in due {
            let say = |started: &AutomationStarted| {
                if let Err(e) = starts.publish(started) {
                    error!("Failed to publish on AutomationStarted#automations-started: {e:?}");
                }
            };
            if let Some(run) = run.begin(say, |run| runs.try_send(run).map_err(|e| e.into_inner())) {
                warn!("too much to do at once: a run is left out");
                let failed = run.orders.iter().map(|o| o.target.clone()).collect();
                house.done(run, failed);
            }
        }
    }
}

/// What the screen asked: the id of a new rule (else 0) and the runs it starts, or why not.
fn answer_to(house: &mut House, ask: Ask, now: Now) -> Result<(u32, Vec<Run>), &'static str> {
    match ask {
        Ask::RunScene(r) => house.run_scene(&r, now).map(|run| (0, vec![run])),
        Ask::SetPresence(r) => house.set_presence(&r, now).map(|due| (0, due)),
        Ask::SetRuleEnabled(r) => house.set_enabled(r.id, r.enabled).map(|()| (0, Vec::new())),
        Ask::CreateRule(r) => house.create(r.rule.get_or_default()).map(|id| (id, Vec::new())),
        Ask::UpdateRule(r) => house.update(r.rule.get_or_default()).map(|()| (0, Vec::new())),
        Ask::DeleteRule(r) => house.delete(r.id).map(|()| (0, Vec::new())),
    }
}

fn ok(id: u32) -> AutomationsResult {
    let mut result = AutomationsResult::new();
    (result.ok, result.id) = (true, id);
    result
}

fn failed(error: &str) -> AutomationsResult {
    let mut result = AutomationsResult::new();
    result.error = error.to_string();
    result
}

/// The runs, one after the other, each command once the one before is answered: the Matter
/// bundle takes them in order anyway, and two scenes at once would mix.
async fn handle_runs(mut runs: mpsc::Receiver<Run>, matter: Arc<OnceLock<MatterClient>>, done: mpsc::UnboundedSender<Done>) {
    while let Some(run) = runs.recv().await {
        let mut failed = Vec::new();
        for _ in 0..SERVICE_WAIT {
            if run.orders.is_empty() || matter.get().is_some() {
                break;
            }
            sleep(Duration::from_secs(1)).await;
        }
        for order in &run.orders {
            let done = match matter.get() {
                None => Err("the Matter service is not there yet".to_string()),
                Some(matter) => send_all(matter, &order.commands).await,
            };
            if let Err(why) = done {
                let device = order.target.device.get_or_default();
                warn!("node {:#x} endpoint {}: {why}", device.node_id, device.endpoint);
                failed.push(order.target.clone());
            }
        }
        info!("a run for {} devices, {} failed", run.orders.len(), failed.len());
        let _ = done.send((run, failed));
    }
}

/// The commands of one device, up to one that fails.
async fn send_all(matter: &MatterClient, commands: &[Command]) -> Result<(), String> {
    for command in commands {
        match send(matter, command).await {
            Ok(result) if result.ok => {}
            Ok(result) => return Err(result.error),
            Err(e) => return Err(format!("{e:?}")),
        }
    }
    Ok(())
}

/// One command of the MatterService: only those a scene or a rule can mean.
async fn send(matter: &MatterClient, command: &Command) -> SdvResult<MatterResult> {
    match command {
        Command::SetOnOff(r) => matter.SetOnOff(r).await,
        Command::MoveToLevel(r) => matter.MoveToLevel(r).await,
        Command::SetSetpoint(r) => matter.SetSetpoint(r).await,
        Command::SetFanMode(r) => matter.SetFanMode(r).await,
        Command::MoveCover(r) => matter.MoveCover(r).await,
        _ => Err(SdvStatus::with_message(SdvStatusCode::InvalidArgument, "not a command of a rule")),
    }
}

/// Every report of the devices into the house, from the last one on (read_on_subscribe); looked
/// for again when the stream ends.
async fn follow_devices(comms: Arc<dyn Communicate>, devices: mpsc::Sender<MatterDevices>) {
    let descriptor = SubscriberDescriptors::<MatterDevices>::MATTER_DEVICES;
    let latest = match SubscribeOptions::builder().read_on_subscribe(true).build() {
        Ok(latest) => latest,
        Err(e) => return error!("no options for a subscription: {e:?}"),
    };
    loop {
        match clientlib::create_registration_event_stream(comms.as_ref(), descriptor).await {
            Ok(mut events) => while events.next().await == Some(Availability::Unavailable) {},
            Err(e) => error!("unable to wait for MatterDevices#matter-devices: {e:?}"),
        }
        match clientlib::create_observer(comms.as_ref(), descriptor, &latest).await {
            Ok(mut observer) => {
                info!("subscribed to MatterDevices#matter-devices");
                while let Some(message) = observer.next().await {
                    match message {
                        Ok(reports) => {
                            for report in reports {
                                let _ = devices.send(report).await;
                            }
                        }
                        Err(e) => error!("Error receiving message on MatterDevices#matter-devices: {e:?}"),
                    }
                }
                warn!("the devices' stream ended");
            }
            Err(e) => error!("Failed to create observer MatterDevices#matter-devices: {e:?}"),
        }
        sleep(AGAIN).await;
    }
}

/// The Matter bundle's service for the actions, once it is there; tried again until there is a
/// client, or no rule would do anything until the next start.
async fn find_matter(comms: Arc<dyn Communicate>, matter: Arc<OnceLock<MatterClient>>) {
    loop {
        match matter_client(comms.as_ref()).await {
            Ok(client) => {
                info!("calling MatterService#matter");
                let _ = matter.set(client);
                return;
            }
            Err(e) => error!("no client of MatterService#matter: {e:?}"),
        }
        sleep(AGAIN).await;
    }
}

/// The client of the Matter bundle's service, once the server is registered.
async fn matter_client(comms: &dyn Communicate) -> SdvResult<MatterClient> {
    let descriptor = ClientDescriptors::<MatterClient>::MATTER;
    let mut events = clientlib::create_server_registration_event_stream(comms, descriptor).await?;
    while events.next().await == Some(Availability::Unavailable) {
        debug!("waiting for MatterService#matter");
    }
    let options = sdv::mw::ClientOptions::builder().timeout(COMMAND_TIMEOUT).build()?;
    clientlib::create_rpc_client(comms, descriptor, options).await
}

/// The AutomationsService server: what the screen asks, into the loop, and its answer.
struct AutomationsServiceRpc {
    asked: mpsc::Sender<Asked>,
}

impl AutomationsServiceRpc {
    async fn pass(&self, caller: &ServiceFqin, ask: Ask) -> SdvResult<AutomationsResult> {
        // the authz policy lets any bundle that declares itself a client call
        if !caller_allowed(caller.get_sdv_package_name(), caller.get_service_bundle_name()) {
            warn!("a request from {caller}: not the dashboard bundle, refused");
            return Err(SdvStatus::new(SdvStatusCode::PermissionDenied));
        }
        let (answer, answered) = oneshot::channel();
        if self.asked.try_send((ask, answer)).is_err() {
            return Ok(failed("too many requests at once"));
        }
        Ok(answered.await.unwrap_or_else(|_| failed("the automations stopped")))
    }
}

#[async_trait::async_trait]
#[allow(non_snake_case)]
impl com_everyware_automations_service_rpc::Interface for AutomationsServiceRpc {
    async fn RunScene(&self, caller_id: ServiceFqin, request: &AutomationsRunScene) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::RunScene(request.clone())).await
    }

    async fn SetPresence(&self, caller_id: ServiceFqin, request: &AutomationsSetPresence) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::SetPresence(request.clone())).await
    }

    async fn SetRuleEnabled(&self, caller_id: ServiceFqin, request: &AutomationsSetRuleEnabled) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::SetRuleEnabled(request.clone())).await
    }

    async fn CreateRule(&self, caller_id: ServiceFqin, request: &AutomationsCreateRule) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::CreateRule(request.clone())).await
    }

    async fn UpdateRule(&self, caller_id: ServiceFqin, request: &AutomationsUpdateRule) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::UpdateRule(request.clone())).await
    }

    async fn DeleteRule(&self, caller_id: ServiceFqin, request: &AutomationsDeleteRule) -> SdvResult<AutomationsResult> {
        self.pass(&caller_id, Ask::DeleteRule(request.clone())).await
    }
}
