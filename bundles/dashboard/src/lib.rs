//! DashboardServiceBundle: the bridge between the house's topics and the screen. It
//! subscribes to what the dashboard shows (`weather`, `news`, `news-thumbnails`,
//! `wifi-networks`, `wifi-state`, `matter-devices`, `agenda`, `automations`, `audience`,
//! catalog/everyware.vsidl) and pushes every update to the panel over binder (screen.rs, interfaces/screen IScreenLink); the
//! panel itself is no SDV participant. The same shape as HAR's HarSdvServiceBundle pushing to harry-app: the
//! screen serves, the bundle calls it. The other way, the screen's commands come into this
//! bundle's sink: a Wi-Fi command (it may carry the password typed on the screen) becomes a call
//! of the Wi-Fi bundle's `WifiService`, a Matter command one of the Matter bundle's
//! `MatterService`, a calendar change one of the calendar bundle's `CalendarService`, a scene or a
//! routine's change one of the automations bundle's `AutomationsService` (SDV RPC,
//! catalog/*_service.proto), and the answer goes back to the screen (the calendar's after the
//! agenda the calendar bundle publishes after the change).
//!
//! The bundle keeps the last value of every topic and sends it again when the panel comes back
//! (it restarted and starts from nothing). Whether the link is up, the panel learns from binder:
//! it watches the bundle's sink (a death recipient), so there is no heartbeat.
//!
//! The service bundle itself is shaped as vsidlc generates it (`vsidlc --services`): a
//! `ServiceBundle` with `SdvComms`, a current-thread runtime, `sdv_main` with the bundle's
//! subscriptions; the business logic is in the `handle_*` functions.

use futures_util::stream::StreamExt;
use log::{debug, error, info, warn};
use protobuf::Message;
use sdv::mw::{clientlib, Availability, Communicate, SdvComms, SubscribeOptions};
use sdv::status::SdvResult;
use com_everyware_automations_service_rpc::Client as AutomationsClient;
use com_everyware_calendar_service_rpc::Client as CalendarClient;
use com_everyware_matter_service_rpc::Client as MatterClient;
use com_everyware_wifi_service_rpc::Client as WifiClient;
use everyware_catalog::automations_service::automations_command::Command as AutomationsCmd;
use everyware_catalog::calendar_service::calendar_command::Command as CalendarCmd;
use everyware_catalog::matter_service::matter_command::Command as MatterCmd;
use everyware_catalog::wifi::wifi_command::Command;
use sdv_mw_rs_com_everyware_dashboard_service_bundle::{ClientDescriptors, DashboardServiceBundle as Bundle, SubscriberDescriptors};
use std::fmt::Debug;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

mod hall;
mod screen;
mod settings;
use screen::{Screen, ScreenCommand};

/// How often the panel is looked for while it is not there, and the sink handed again while it
/// does not take it.
const TICK: Duration = Duration::from_secs(1);
/// The deadline of a WifiService call: a connect is answered when the network is joined or
/// the supplicant gave up on it (the Wi-Fi bundle answers within 35 s).
const WIFI_CALL_TIMEOUT: Duration = Duration::from_secs(40);
/// The deadline of a MatterService call: a pairing is answered within the Matter bundle's
/// 150 s, a device command within its 20 s.
const MATTER_CALL_TIMEOUT: Duration = Duration::from_secs(160);
/// The deadline of a CalendarService call: the calendar bundle takes a change within 70 s and
/// answers within 65 s from then on (Google's answers, then the read of the agenda).
const CALENDAR_CALL_TIMEOUT: Duration = Duration::from_secs(150);
/// The audience bundle's stream ended: looked for again after this.
const AUDIENCE_AGAIN: Duration = Duration::from_secs(5);
/// The deadline of an AutomationsService call: the automations bundle answers at once (a scene's
/// commands go on after the answer).
const AUTOMATIONS_CALL_TIMEOUT: Duration = Duration::from_secs(10);

type Agenda = everyware_catalog::calendar::Agenda;
type Automations = everyware_catalog::automations::Automations;
type Audience = everyware_catalog::audience::Audience;
type News = everyware_catalog::news::NewsFeed;
type Thumbnail = everyware_catalog::news::NewsThumbnail;
type Thumbnails = everyware_catalog::news::NewsThumbnails;
type Weather = everyware_catalog::weather::Weather;
type WifiNetworks = everyware_catalog::wifi::WifiNetworks;
type WifiState = everyware_catalog::wifi::WifiState;
type WifiCommand = everyware_catalog::wifi::WifiCommand;
type WifiResult = everyware_catalog::wifi_service::WifiResult;
type MatterDevices = everyware_catalog::matter::MatterDevices;
type MatterCommand = everyware_catalog::matter_service::MatterCommand;
type MatterResult = everyware_catalog::matter_service::MatterResult;
type CalendarCommand = everyware_catalog::calendar_service::CalendarCommand;
type CalendarResult = everyware_catalog::calendar_service::CalendarResult;
type AutomationsCommand = everyware_catalog::automations_service::AutomationsCommand;
type AutomationsResult = everyware_catalog::automations_service::AutomationsResult;

/// The last value of every topic, sent again when the panel comes back.
#[derive(Default)]
struct Last {
    weather: Option<Weather>,
    news: Option<News>,
    /// The thumbnails of the stories of the last feed, by id.
    thumbnails: std::collections::BTreeMap<u64, Thumbnail>,
    wifi_networks: Option<WifiNetworks>,
    wifi_state: Option<WifiState>,
    matter_devices: Option<MatterDevices>,
    agenda: Option<Agenda>,
    automations: Option<Automations>,
    audience: Option<Audience>,
    /// The settings groups the screen shows, by name (settings.rs).
    settings: std::collections::BTreeMap<String, user_preferences_api::change_notifier::OnSettingsChangeRequest>,
}

/// The services the screen's commands go to, once they are there (the bundles start in any
/// order).
#[derive(Default)]
struct Services {
    wifi: OnceLock<Arc<WifiClient>>,
    matter: OnceLock<Arc<MatterClient>>,
    calendar: OnceLock<Arc<CalendarClient>>,
    automations: OnceLock<Arc<AutomationsClient>>,
}

sdv::lifecycle::register_service_bundle!(DashboardServiceBundle);

struct DashboardServiceBundle {
    cancellation_token: Option<CancellationToken>,
    context: ContextRef,
}

impl ServiceBundle for DashboardServiceBundle {
    fn new(context: ContextRef) -> Self {
        if let Err(err) = sdv::tracing::try_init_tracing() {
            warn!("Failed to init service bundles tracing: {err}");
        }
        Self { cancellation_token: None, context }
    }

    fn on_start(&mut self) {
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
                let comms = Arc::new(SdvComms { context });
                let res = tokio::select! {
                    res = sdv_main(context, comms) => res,
                    () = cancellation_token.cancelled() => Err(sdv::status::SdvStatus::new(sdv::status::SdvStatusCode::Cancelled)),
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

/// Waits until a publisher registered the topic (as the generated bundles do).
async fn wait_for_publisher_to_be_available<Proto: protobuf::Message + Debug>(
    comms: &dyn Communicate,
    descriptor: &clientlib::SubscriberDescriptor<Proto>,
) -> SdvResult<()> {
    let mut event_stream = clientlib::create_registration_event_stream(comms, descriptor).await.map_err(|e| {
        error!("unable to generate a registration event: {e:?}");
        e
    })?;
    loop {
        match event_stream.next().await {
            Some(Availability::Available) => break,
            Some(Availability::Unavailable) => debug!("Still waiting for publisher..."),
            None => break,
        }
    }
    Ok(())
}

async fn sdv_main(context: ContextRef, comms: Arc<dyn Communicate>) -> SdvResult<()> {
    info!("Starting service bundle 'DashboardServiceBundle'");
    let (changes_tx, changes_rx) = unbounded_channel();
    let notifier = Arc::new(settings::Notifier { changes: changes_tx });
    let _service_bundle = match Bundle::builder()
        .set_comms(comms.clone())
        .set_server_com_android_sdv_user_preferences_view_change_notifier(notifier)
        .build()
        .await
    {
        Ok(service) => service,
        Err(e) => {
            error!("Failed to build service bundle: {e}");
            return Err(sdv::status::SdvStatus::with_message(sdv::status::SdvStatusCode::Internal, e.to_string()));
        }
    };

    let (commands_tx, commands_rx) = unbounded_channel();
    let (deaths_tx, deaths_rx) = unbounded_channel();
    let screen = Arc::new(Screen::new(commands_tx, deaths_tx));
    let last = Arc::new(Mutex::new(Last::default()));
    let services = Arc::new(Services::default());
    let (settings_tx, settings_rx) = unbounded_channel();

    let mut futures_join_set = tokio::task::JoinSet::new();
    futures_join_set.spawn(handle_screen(screen.clone(), last.clone(), deaths_rx));
    futures_join_set.spawn(handle_commands(commands_rx, screen.clone(), services.clone(), settings_tx));
    // The device's settings on their own: user_preferences and the groups' owners come in any
    // order.
    tokio::spawn(settings::settings_link(context, comms.clone(), screen.clone(), last.clone(), changes_rx, settings_rx));
    // The services the commands go to, each on its own: a bundle may come late or not at all.
    // Not in the join set: they end once their service is found.
    tokio::spawn(find_wifi(comms.clone(), services.clone()));
    // The Matter devices on their own too: the subscriptions below wait for their publishers
    // one after the other.
    tokio::spawn(matter_link(comms.clone(), screen.clone(), last.clone(), services.clone()));
    // The agenda on its own as well: the subscriptions below wait for their publishers one after
    // the other, and a product may carry the calendar without the news or the other way round.
    tokio::spawn(agenda_link(comms.clone(), screen.clone(), last.clone()));
    tokio::spawn(find_calendar(comms.clone(), services.clone()));
    // The house's scenes and rules the same way.
    tokio::spawn(automations_link(comms.clone(), screen.clone(), last.clone()));
    tokio::spawn(find_automations(comms.clone(), services.clone()));
    // The hall of a talk as well: most houses have none.
    tokio::spawn(audience_link(comms.clone(), screen.clone(), last.clone()));
    // The publishers may start later than this bundle: every subscription waits on its own.
    // Every topic is state (the weather now, the feed now, the networks now): a subscription
    // gets the publication's last message at once (read_on_subscribe), so what a bundle
    // published before this one subscribed reaches the screen (the thumbnails of a feed are
    // one message for this).
    let latest = SubscribeOptions::builder().read_on_subscribe(true).build()?;
    let weather = SubscriberDescriptors::<Weather>::WEATHER;
    if wait_for_publisher_to_be_available(comms.as_ref(), weather).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), weather, &latest).await {
            Ok(observer) => {
                futures_join_set.spawn(handle_weather_observer(observer, screen.clone(), last.clone()));
            }
            Err(e) => error!("Failed to create observer Weather#WEATHER: {e:?}"),
        }
    }
    let networks = SubscriberDescriptors::<WifiNetworks>::WIFI_NETWORKS;
    if wait_for_publisher_to_be_available(comms.as_ref(), networks).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), networks, &latest).await {
            Ok(observer) => {
                futures_join_set.spawn(handle_wifi_networks_observer(observer, screen.clone(), last.clone()));
            }
            Err(e) => error!("Failed to create observer WifiNetworks#wifi-networks: {e:?}"),
        }
    }
    let state = SubscriberDescriptors::<WifiState>::WIFI_STATE;
    if wait_for_publisher_to_be_available(comms.as_ref(), state).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), state, &latest).await {
            Ok(observer) => {
                futures_join_set.spawn(handle_wifi_state_observer(observer, screen.clone(), last.clone()));
            }
            Err(e) => error!("Failed to create observer WifiState#wifi-state: {e:?}"),
        }
    }
    let news = SubscriberDescriptors::<News>::NEWS;
    if wait_for_publisher_to_be_available(comms.as_ref(), news).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), news, &latest).await {
            Ok(observer) => {
                futures_join_set.spawn(handle_news_observer(observer, screen.clone(), last.clone()));
            }
            Err(e) => error!("Failed to create observer NewsFeed#news: {e:?}"),
        }
    }
    let thumbnails = SubscriberDescriptors::<Thumbnails>::NEWS_THUMBNAILS;
    if wait_for_publisher_to_be_available(comms.as_ref(), thumbnails).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), thumbnails, &latest).await {
            Ok(observer) => {
                futures_join_set.spawn(handle_thumbnail_observer(observer, screen.clone(), last.clone()));
            }
            Err(e) => error!("Failed to create observer NewsThumbnails#news-thumbnails: {e:?}"),
        }
    }
    while let Some(e) = futures_join_set.join_next().await {
        error!("Future joined with result: {e:?}");
    }
    Ok(())
}

type Observer<T> = std::pin::Pin<Box<dyn futures::Stream<Item = SdvResult<Vec<T>>> + Send>>;

/// Every message of the weather topic goes to the screen; the last one is kept.
async fn handle_weather_observer(mut observer: Observer<Weather>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to Weather#weather");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for weather in messages {
                    info!("weather {} °C at {}, {} hours", weather.temperature_c, weather.time, weather.hourly.len());
                    screen.publish_weather(&weather);
                    last.lock().expect("last values").weather = Some(weather);
                }
            }
            Err(e) => error!("Error receiving message on Weather#WEATHER: {e:?}"),
        }
    }
    warn!("the weather stream ended");
}

/// Every feed of the news topic goes to the screen; the last one is kept.
async fn handle_news_observer(mut observer: Observer<News>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to NewsFeed#news");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for news in messages {
                    info!("{} news stories", news.stories.len());
                    screen.publish_news(&news);
                    let mut last = last.lock().expect("last values");
                    // the thumbnails of stories that left the feed go
                    last.thumbnails.retain(|id, _| news.stories.iter().any(|s| s.id == *id));
                    last.news = Some(news);
                }
            }
            Err(e) => error!("Error receiving message on NewsFeed#news: {e:?}"),
        }
    }
    warn!("the news stream ended");
}

/// Every thumbnail goes to the screen; the ones of the current feed are kept.
async fn handle_thumbnail_observer(mut observer: Observer<Thumbnails>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to NewsThumbnails#news-thumbnails");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for thumbnail in messages.into_iter().flat_map(|m| m.thumbnails) {
                    debug!("thumbnail of story {}", thumbnail.id);
                    screen.publish_thumbnail(&thumbnail);
                    last.lock().expect("last values").thumbnails.insert(thumbnail.id, thumbnail);
                }
            }
            Err(e) => error!("Error receiving message on NewsThumbnails#news-thumbnails: {e:?}"),
        }
    }
    warn!("the thumbnail stream ended");
}

/// The agenda to the screen, once its publication is there.
async fn agenda_link(comms: Arc<dyn Communicate>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    let Ok(latest) = SubscribeOptions::builder().read_on_subscribe(true).build() else { return };
    let agenda = SubscriberDescriptors::<Agenda>::AGENDA;
    if wait_for_publisher_to_be_available(comms.as_ref(), agenda).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), agenda, &latest).await {
            Ok(observer) => handle_agenda_observer(observer, screen, last).await,
            Err(e) => error!("Failed to create observer Agenda#agenda: {e:?}"),
        }
    }
}

/// Every agenda goes to the screen; the last one is kept.
async fn handle_agenda_observer(mut observer: Observer<Agenda>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to Agenda#agenda");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for agenda in messages {
                    info!("agenda: {:?}, {} events", agenda.link, agenda.events.len());
                    screen.publish_agenda(&agenda);
                    last.lock().expect("last values").agenda = Some(agenda);
                }
            }
            Err(e) => error!("Error receiving message on Agenda#agenda: {e:?}"),
        }
    }
    warn!("the agenda stream ended");
}

/// The house's scenes, rules and log to the screen, once their publication is there; the last
/// ones are kept.
async fn automations_link(comms: Arc<dyn Communicate>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    let Ok(latest) = SubscribeOptions::builder().read_on_subscribe(true).build() else { return };
    let descriptor = SubscriberDescriptors::<Automations>::AUTOMATIONS;
    if wait_for_publisher_to_be_available(comms.as_ref(), descriptor).await.is_err() {
        return;
    }
    let mut observer = match clientlib::create_observer(comms.as_ref(), descriptor, &latest).await {
        Ok(observer) => observer,
        Err(e) => return error!("Failed to create observer Automations#automations: {e:?}"),
    };
    info!("subscribed to Automations#automations");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for automations in messages {
                    debug!("{} scenes, {} rules, {} log entries", automations.scenes.len(), automations.rules.len(), automations.log.len());
                    screen.publish_automations(&automations);
                    last.lock().expect("last values").automations = Some(automations);
                }
            }
            Err(e) => error!("Error receiving message on Automations#automations: {e:?}"),
        }
    }
    warn!("the automations stream ended");
}

/// The hall of a talk to the screen (hall.rs). A bundle that went leaves no count behind.
async fn audience_link(comms: Arc<dyn Communicate>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    let Ok(latest) = SubscribeOptions::builder().read_on_subscribe(true).build() else { return };
    let descriptor = SubscriberDescriptors::<Audience>::AUDIENCE;
    let subscribe = || async {
        clientlib::create_observer(comms.as_ref(), descriptor, &latest).await.map_err(|e| error!("Failed to create observer Audience#audience: {e:?}")).ok()
    };
    let show = |audience: Audience| {
        screen.publish_audience(&audience);
        last.lock().expect("last values").audience = Some(audience);
    };
    loop {
        match clientlib::create_registration_event_stream(comms.as_ref(), descriptor).await {
            Ok(events) => hall::follow(events.map(|event| event == Availability::Available), subscribe, show).await,
            Err(e) => error!("unable to generate a registration event: {e:?}"),
        }
        sleep(AUDIENCE_AGAIN).await;
    }
}

/// Every message of the networks topic goes to the screen; the last one is kept.
async fn handle_wifi_networks_observer(mut observer: Observer<WifiNetworks>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to WifiNetworks#wifi-networks");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for message in messages {
                    info!("{} Wi-Fi networks", message.networks.len());
                    screen.publish_networks(&message);
                    last.lock().expect("last values").wifi_networks = Some(message);
                }
            }
            Err(e) => error!("Error receiving message on WifiNetworks#wifi-networks: {e:?}"),
        }
    }
    warn!("the Wi-Fi networks stream ended");
}

/// Every message of the state topic goes to the screen; the last one is kept.
async fn handle_wifi_state_observer(mut observer: Observer<WifiState>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to WifiState#wifi-state");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for message in messages {
                    info!("Wi-Fi {:?} {:?}", message.connection, message.ssid);
                    screen.publish_state(&message);
                    last.lock().expect("last values").wifi_state = Some(message);
                }
            }
            Err(e) => error!("Error receiving message on WifiState#wifi-state: {e:?}"),
        }
    }
    warn!("the Wi-Fi state stream ended");
}

/// The Matter devices to the screen, and the Matter bundle's service for the screen's commands,
/// once its publication and its service are there.
async fn matter_link(comms: Arc<dyn Communicate>, screen: Arc<Screen>, last: Arc<Mutex<Last>>, services: Arc<Services>) {
    let Ok(latest) = SubscribeOptions::builder().read_on_subscribe(true).build() else { return };
    let devices = SubscriberDescriptors::<MatterDevices>::MATTER_DEVICES;
    if wait_for_publisher_to_be_available(comms.as_ref(), devices).await.is_ok() {
        match clientlib::create_observer(comms.as_ref(), devices, &latest).await {
            Ok(observer) => {
                tokio::spawn(handle_matter_observer(observer, screen, last));
            }
            Err(e) => error!("Failed to create observer MatterDevices#matter-devices: {e:?}"),
        }
    }
    if let Some(matter) = create_matter_client(comms.as_ref()).await {
        let _ = services.matter.set(Arc::new(matter));
    }
}

/// Every message of the Matter topic goes to the screen; the last one is kept.
async fn handle_matter_observer(mut observer: Observer<MatterDevices>, screen: Arc<Screen>, last: Arc<Mutex<Last>>) {
    info!("subscribed to MatterDevices#matter-devices");
    while let Some(message) = observer.next().await {
        match message {
            Ok(messages) => {
                for devices in messages {
                    debug!("{} Matter nodes", devices.nodes.len());
                    screen.publish_matter_devices(&devices);
                    last.lock().expect("last values").matter_devices = Some(devices);
                }
            }
            Err(e) => error!("Error receiving message on MatterDevices#matter-devices: {e:?}"),
        }
    }
    warn!("the Matter devices stream ended");
}

/// The client of the Matter bundle's MatterService, once the server is registered.
async fn create_matter_client(comms: &dyn Communicate) -> Option<MatterClient> {
    let descriptor = ClientDescriptors::<MatterClient>::MATTER;
    let Ok(mut events) = clientlib::create_server_registration_event_stream(comms, descriptor).await else {
        error!("Failed to create the registration event stream of MatterService#matter");
        return None;
    };
    while let Some(event) = events.next().await {
        if event == Availability::Available {
            break;
        }
        debug!("waiting for MatterService#matter");
    }
    let options = sdv::mw::ClientOptions::builder().timeout_in_sec(MATTER_CALL_TIMEOUT.as_secs() as u32).build().ok()?;
    match clientlib::create_rpc_client(comms, descriptor, options).await {
        Ok(client) => {
            info!("calling MatterService#matter");
            Some(client)
        }
        Err(e) => {
            error!("Failed to create the client of MatterService#matter: {e:?}");
            None
        }
    }
}

/// The calendar bundle's CalendarService for the screen's changes, once it is there.
async fn find_calendar(comms: Arc<dyn Communicate>, services: Arc<Services>) {
    let descriptor = ClientDescriptors::<CalendarClient>::CALENDAR;
    let Ok(mut events) = clientlib::create_server_registration_event_stream(comms.as_ref(), descriptor).await else {
        error!("Failed to create the registration event stream of CalendarService#calendar");
        return;
    };
    while let Some(event) = events.next().await {
        if event == Availability::Available {
            break;
        }
        debug!("waiting for CalendarService#calendar");
    }
    let Ok(options) = sdv::mw::ClientOptions::builder().timeout_in_sec(CALENDAR_CALL_TIMEOUT.as_secs() as u32).build() else { return };
    match clientlib::create_rpc_client(comms.as_ref(), descriptor, options).await {
        Ok(client) => {
            info!("calling CalendarService#calendar");
            let _ = services.calendar.set(Arc::new(client));
        }
        Err(e) => error!("Failed to create the client of CalendarService#calendar: {e:?}"),
    }
}

/// The automations bundle's AutomationsService for the screen's commands, once it is there.
async fn find_automations(comms: Arc<dyn Communicate>, services: Arc<Services>) {
    let descriptor = ClientDescriptors::<AutomationsClient>::AUTOMATIONS;
    let Ok(mut events) = clientlib::create_server_registration_event_stream(comms.as_ref(), descriptor).await else {
        error!("Failed to create the registration event stream of AutomationsService#automations");
        return;
    };
    while let Some(event) = events.next().await {
        if event == Availability::Available {
            break;
        }
        debug!("waiting for AutomationsService#automations");
    }
    let Ok(options) = sdv::mw::ClientOptions::builder().timeout(AUTOMATIONS_CALL_TIMEOUT).build() else { return };
    match clientlib::create_rpc_client(comms.as_ref(), descriptor, options).await {
        Ok(client) => {
            info!("calling AutomationsService#automations");
            let _ = services.automations.set(Arc::new(client));
        }
        Err(e) => error!("Failed to create the client of AutomationsService#automations: {e:?}"),
    }
}

/// The Wi-Fi bundle's WifiService for the screen's commands, once it is there.
async fn find_wifi(comms: Arc<dyn Communicate>, services: Arc<Services>) {
    if let Some(wifi) = create_wifi_client(comms.as_ref()).await {
        let _ = services.wifi.set(Arc::new(wifi));
    }
}

/// The client of the Wi-Fi bundle's WifiService, once the server is registered.
async fn create_wifi_client(comms: &dyn Communicate) -> Option<WifiClient> {
    let descriptor = ClientDescriptors::<WifiClient>::WIFI;
    let Ok(mut events) = clientlib::create_server_registration_event_stream(comms, descriptor).await else {
        error!("Failed to create the registration event stream of WifiService#wifi");
        return None;
    };
    while let Some(event) = events.next().await {
        if event == Availability::Available {
            break;
        }
        debug!("waiting for WifiService#wifi");
    }
    let options = sdv::mw::ClientOptions::builder().timeout_in_sec(WIFI_CALL_TIMEOUT.as_secs() as u32).build().ok()?;
    match clientlib::create_rpc_client(comms, descriptor, options).await {
        Ok(client) => {
            info!("calling WifiService#wifi");
            Some(client)
        }
        Err(e) => {
            error!("Failed to create the client of WifiService#wifi: {e:?}");
            None
        }
    }
}

/// The panel over binder: looked for every tick while it is not there, and handed the sink
/// until it takes it; once it took it (it started, restarted, or stopped refusing), it gets
/// every last value again. Its death comes as a message.
async fn handle_screen(screen: Arc<Screen>, last: Arc<Mutex<Last>>, mut deaths: UnboundedReceiver<u64>) {
    loop {
        if screen.connect() {
            resend(&screen, &last);
        }
        tokio::select! {
            Some(generation) = deaths.recv() => screen.on_death(generation),
            () = sleep(TICK) => {}
        }
    }
}

/// The last values to a panel that starts from nothing.
fn resend(screen: &Screen, last: &Mutex<Last>) {
    let (weather, news, thumbnails, networks, state, matter, agenda, automations, audience, settings) = {
        let last = last.lock().expect("last values");
        (
            last.weather.clone(),
            last.news.clone(),
            last.thumbnails.values().cloned().collect::<Vec<_>>(),
            last.wifi_networks.clone(),
            last.wifi_state.clone(),
            last.matter_devices.clone(),
            last.agenda.clone(),
            last.automations.clone(),
            last.audience.clone(),
            last.settings.values().cloned().collect::<Vec<_>>(),
        )
    };
    if let Some(weather) = weather {
        screen.publish_weather(&weather);
    }
    if let Some(news) = news {
        screen.publish_news(&news);
    }
    for thumbnail in &thumbnails {
        screen.publish_thumbnail(thumbnail);
    }
    if let Some(networks) = networks {
        screen.publish_networks(&networks);
    }
    if let Some(state) = state {
        screen.publish_state(&state);
    }
    if let Some(matter) = matter {
        screen.publish_matter_devices(&matter);
    }
    if let Some(agenda) = agenda {
        screen.publish_agenda(&agenda);
    }
    if let Some(automations) = automations {
        screen.publish_automations(&automations);
    }
    if let Some(audience) = audience {
        screen.publish_audience(&audience);
    }
    for group in &settings {
        screen.publish_settings(group);
    }
}

/// The screen's commands: the panel calls this bundle's sink (screen.rs) on a binder thread.
/// Every command is a call of the owning bundle's service in a task of its own (a connect waits
/// for its outcome; a scan meanwhile does not wait for it), and its answer goes back to the
/// screen.
async fn handle_commands(
    mut commands: UnboundedReceiver<ScreenCommand>,
    screen: Arc<Screen>,
    services: Arc<Services>,
    settings: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    while let Some(command) = commands.recv().await {
        match command {
            ScreenCommand::Wifi(bytes) => {
                let Ok(command) = WifiCommand::parse_from_bytes(&bytes) else {
                    warn!("a Wi-Fi command that does not parse");
                    continue;
                };
                tokio::spawn(call_wifi(screen.clone(), services.wifi.get().cloned(), command));
            }
            ScreenCommand::Matter(bytes) => {
                let Ok(command) = MatterCommand::parse_from_bytes(&bytes) else {
                    warn!("a Matter command that does not parse");
                    continue;
                };
                tokio::spawn(call_matter(screen.clone(), services.matter.get().cloned(), command));
            }
            // settings.rs checks and passes it
            ScreenCommand::Settings(bytes) => {
                let _ = settings.send(bytes);
            }
            ScreenCommand::Calendar(bytes) => {
                let Ok(command) = CalendarCommand::parse_from_bytes(&bytes) else {
                    warn!("a calendar command that does not parse");
                    continue;
                };
                tokio::spawn(call_calendar(screen.clone(), services.calendar.get().cloned(), command));
            }
            ScreenCommand::Automations(bytes) => {
                let Ok(command) = AutomationsCommand::parse_from_bytes(&bytes) else {
                    warn!("an automations command that does not parse");
                    continue;
                };
                tokio::spawn(call_automations(screen.clone(), services.automations.get().cloned(), command));
            }
        }
    }
}

/// One Wi-Fi command: the call, then its answer to the screen (a call that did not get through
/// is an answer too: the screen must not wait for a connect that never started).
async fn call_wifi(screen: Arc<Screen>, wifi: Option<Arc<WifiClient>>, command: WifiCommand) {
    let (name, ssid) = match &command.command {
        Some(Command::Scan(_)) => ("scan", String::new()),
        Some(Command::Connect(c)) => ("connect", c.ssid.clone()),
        Some(Command::Forget(f)) => ("forget", f.ssid.clone()),
        Some(Command::Disconnect(_)) => ("disconnect", String::new()),
        Some(_) | None => return,
    };
    let Some(wifi) = wifi else {
        warn!("Wi-Fi {name} {ssid:?}: the Wi-Fi service is not there yet");
        screen.publish_wifi_result(name, &ssid, &failed("the Wi-Fi service is not there yet"));
        return;
    };
    let answer = match command.command {
        Some(Command::Scan(scan)) => wifi.Scan(&scan).await.map(|_| ok()),
        Some(Command::Connect(connect)) => wifi.Connect(&connect).await,
        Some(Command::Forget(forget)) => wifi.Forget(&forget).await,
        Some(Command::Disconnect(disconnect)) => wifi.Disconnect(&disconnect).await,
        Some(_) | None => return,
    };
    // the password is in the request only, never in the log
    let result = match answer {
        Ok(result) => {
            info!("Wi-Fi {name} {ssid:?}: ok {} {:?}", result.ok, result.error);
            result
        }
        Err(e) => {
            warn!("Wi-Fi {name} {ssid:?}: the call failed: {e:?}");
            failed("the Wi-Fi service did not answer")
        }
    };
    screen.publish_wifi_result(name, &ssid, &result);
}

fn ok() -> WifiResult {
    let mut result = WifiResult::new();
    result.ok = true;
    result
}

fn failed(error: &str) -> WifiResult {
    let mut result = WifiResult::new();
    result.error = error.to_string();
    result
}

/// One calendar change or the unlink of the account: the call, then its answer to the screen (a
/// call that did not get through too: the screen must not wait for it). The calendar bundle
/// publishes the agenda after the change before it answers.
async fn call_calendar(screen: Arc<Screen>, calendar: Option<Arc<CalendarClient>>, command: CalendarCommand) {
    let (name, event_id) = match &command.command {
        Some(CalendarCmd::Respond(r)) => ("respond", r.event_id.clone()),
        Some(CalendarCmd::Delete(r)) => ("delete", r.event_id.clone()),
        Some(CalendarCmd::Disconnect(_)) => ("disconnect", String::new()),
        Some(_) | None => return,
    };
    let again = |error: &str| {
        let mut result = CalendarResult::new();
        result.failure = everyware_catalog::calendar_service::CalendarFailure::CALENDAR_FAILURE_AGAIN.into();
        result.error = error.to_string();
        result
    };
    let Some(calendar) = calendar else {
        warn!("calendar {name} {event_id:?}: the calendar service is not there yet");
        screen.publish_calendar_result(name, &event_id, &again("the calendar service is not there yet"));
        return;
    };
    let answer: SdvResult<CalendarResult> = match command.command {
        Some(CalendarCmd::Respond(r)) => calendar.Respond(&r).await,
        Some(CalendarCmd::Delete(r)) => calendar.Delete(&r).await,
        Some(CalendarCmd::Disconnect(r)) => calendar.Disconnect(&r).await,
        Some(_) | None => return,
    };
    let result = match answer {
        Ok(result) => {
            info!("calendar {name} {event_id:?}: ok {} {:?} {:?}", result.ok, result.failure, result.error);
            result
        }
        Err(e) => {
            warn!("calendar {name} {event_id:?}: the call failed: {e:?}");
            again("the calendar service did not answer")
        }
    };
    screen.publish_calendar_result(name, &event_id, &result);
}

/// One command for the automations, then its answer to the screen (a call that did not get
/// through too).
async fn call_automations(screen: Arc<Screen>, automations: Option<Arc<AutomationsClient>>, command: AutomationsCommand) {
    let (name, id) = match &command.command {
        Some(AutomationsCmd::RunScene(r)) => ("run-scene", r.id),
        Some(AutomationsCmd::SetPresence(_)) => ("presence", 0),
        Some(AutomationsCmd::SetRuleEnabled(r)) => ("enable", r.id),
        Some(AutomationsCmd::CreateRule(_)) => ("create", 0),
        Some(AutomationsCmd::UpdateRule(r)) => ("update", r.rule.id),
        Some(AutomationsCmd::DeleteRule(r)) => ("delete", r.id),
        Some(_) | None => return,
    };
    let request = command.request;
    let fail = |error: &str| {
        let mut result = AutomationsResult::new();
        result.request = request;
        result.error = error.to_string();
        result
    };
    let Some(automations) = automations else {
        warn!("automations {name} {id}: the automations service is not there yet");
        screen.publish_automations_result(name, id, &fail("the automations service is not there yet"));
        return;
    };
    let answer = match command.command {
        Some(AutomationsCmd::RunScene(r)) => automations.RunScene(&r).await,
        Some(AutomationsCmd::SetPresence(r)) => automations.SetPresence(&r).await,
        Some(AutomationsCmd::SetRuleEnabled(r)) => automations.SetRuleEnabled(&r).await,
        Some(AutomationsCmd::CreateRule(r)) => automations.CreateRule(&r).await,
        Some(AutomationsCmd::UpdateRule(r)) => automations.UpdateRule(&r).await,
        Some(AutomationsCmd::DeleteRule(r)) => automations.DeleteRule(&r).await,
        Some(_) | None => return,
    };
    let result = match answer {
        Ok(mut result) => {
            info!("automations {name} {id}: ok {} {:?}", result.ok, result.error);
            result.request = request;
            result
        }
        Err(e) => {
            warn!("automations {name} {id}: the call failed: {e:?}");
            fail("the automations service did not answer")
        }
    };
    screen.publish_automations_result(name, id, &result);
}

/// One Matter command, then its answer to the screen (a call that did not get through too).
async fn call_matter(screen: Arc<Screen>, matter: Option<Arc<MatterClient>>, command: MatterCommand) {
    let (name, node_id, endpoint) = match &command.command {
        Some(MatterCmd::Pair(_)) => ("pair", 0, 0),
        Some(MatterCmd::SetOnOff(r)) => ("on-off", r.node_id, r.endpoint),
        Some(MatterCmd::MoveToLevel(r)) => ("level", r.node_id, r.endpoint),
        Some(MatterCmd::SetSetpoint(r)) => ("setpoint", r.node_id, r.endpoint),
        Some(MatterCmd::SetSystemMode(r)) => ("system-mode", r.node_id, r.endpoint),
        Some(MatterCmd::SetFanMode(r)) => ("fan-mode", r.node_id, r.endpoint),
        Some(MatterCmd::Rename(r)) => ("rename", r.node_id, r.endpoint),
        Some(MatterCmd::SetRoom(r)) => ("room", r.node_id, r.endpoint),
        Some(MatterCmd::MoveCover(r)) => ("cover", r.node_id, r.endpoint),
        Some(_) | None => return,
    };
    let fail = |error: &str| {
        let mut result = MatterResult::new();
        result.error = error.to_string();
        result
    };
    let Some(matter) = matter else {
        warn!("Matter {name} node {node_id:#x} ep{endpoint}: the Matter service is not there yet");
        screen.publish_matter_result(name, node_id, endpoint, &fail("the Matter service is not there yet"));
        return;
    };
    let answer = match command.command {
        Some(MatterCmd::Pair(r)) => matter.Pair(&r).await,
        Some(MatterCmd::SetOnOff(r)) => matter.SetOnOff(&r).await,
        Some(MatterCmd::MoveToLevel(r)) => matter.MoveToLevel(&r).await,
        Some(MatterCmd::SetSetpoint(r)) => matter.SetSetpoint(&r).await,
        Some(MatterCmd::SetSystemMode(r)) => matter.SetSystemMode(&r).await,
        Some(MatterCmd::SetFanMode(r)) => matter.SetFanMode(&r).await,
        Some(MatterCmd::Rename(r)) => matter.Rename(&r).await,
        Some(MatterCmd::SetRoom(r)) => matter.SetRoom(&r).await,
        Some(MatterCmd::MoveCover(r)) => matter.MoveCover(&r).await,
        Some(_) | None => return,
    };
    let result = match answer {
        Ok(result) => {
            info!("Matter {name} node {node_id:#x} ep{endpoint}: ok {} {:?}", result.ok, result.error);
            result
        }
        Err(e) => {
            warn!("Matter {name} node {node_id:#x} ep{endpoint}: the call failed: {e:?}");
            fail("the Matter service did not answer")
        }
    };
    screen.publish_matter_result(name, node_id, endpoint, &result);
}
