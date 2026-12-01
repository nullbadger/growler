//! Code-first ramp tower. The types and `#[object]` impls are the schema.

use std::sync::Arc;

use tokio::sync::Mutex;

use growler::exec::{
    Ctx, DenyFields, Engine, ExecConfig, ExecError, FieldCall, Fill, Identity, MemoryIdempotency,
    MemoryNotifier, Output, Parent, Resolve, Window,
};
use growler::wire::{CheckedSelection, ErrorCode, Request, Response};
use growler::{object, GrowlType, Limits, Schema};

const PULSE: &[u8] = b"ramp-pulse";
const BOARD_TOPIC: &[u8] = b"ramp-board";
const NOW: i64 = 1_700_000_000_000;
const MINUTE: i64 = 60_000;
const BOARD_ID: i64 = 1;
const LIST_BOUND: usize = 12;

#[derive(GrowlType, Clone, Copy, PartialEq, Eq)]
enum Role {
    #[growl(name = "captain")]
    Captain,
    #[growl(name = "firstOfficer")]
    FirstOfficer,
    #[growl(name = "cabin")]
    Cabin,
}

#[derive(GrowlType, Clone, Copy, PartialEq, Eq)]
enum StandKind {
    #[growl(name = "gate")]
    Gate,
    #[growl(name = "remote")]
    Remote,
    #[growl(name = "hangar")]
    Hangar,
}

#[derive(GrowlType, Clone)]
struct Geo {
    lat: f64,
    lon: f64,
}

#[derive(GrowlType, Clone)]
struct Weather {
    summary: String,
    wind_kt: i64,
    ceiling_ft: i64,
}

#[derive(GrowlType, Clone)]
struct TypeCard {
    name: String,
    seats: i64,
    range_nm: i64,
}

#[derive(GrowlType, Clone)]
struct DelayInput {
    flight_id: i64,
    minutes: i64,
    note: String,
}

#[derive(GrowlType, Clone)]
struct TapeLine {
    at: i64,
    text: String,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Airport {
    #[growl(key)]
    id: i64,
    code: String,
    city: String,
    weather: Weather,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Stand {
    #[growl(key)]
    id: i64,
    code: String,
    kind: StandKind,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Aircraft {
    #[growl(key)]
    id: i64,
    tail: String,
    #[growl(name = "type")]
    r#type: TypeCard,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Person {
    #[growl(key)]
    id: i64,
    name: String,
    role: Role,
    certificate: Vec<u8>,
}

#[derive(GrowlType, Clone)]
enum Phase {
    #[growl(name = "scheduled")]
    Scheduled { departs: i64 },
    #[growl(name = "boarding")]
    Boarding { stand: Stand, started: i64 },
    #[growl(name = "airborne")]
    Airborne {
        altitude: i64,
        eta: i64,
        position: Geo,
    },
    #[growl(name = "diverted")]
    Diverted {
        #[growl(name = "to")]
        r#to: Airport,
        reason: String,
    },
    #[growl(name = "arrived")]
    Arrived { actual: i64 },
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Movement {
    #[growl(key)]
    id: i64,
    at: i64,
    note: String,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Flight {
    #[growl(key)]
    id: i64,
    ident: String,
    phase: Phase,
    plan: Vec<u8>,
    pax: i64,
    slipped: i64,
    #[growl(bounded = 8)]
    manifest: Vec<String>,
    note: Option<String>,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Board {
    #[growl(key)]
    id: i64,
    now: i64,
}

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Flights;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Fleet;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Airports;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct People;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Stands;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Tape;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Desk;

#[derive(GrowlType, Clone)]
#[growl(object)]
struct Root;

#[object]
impl Airport {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?.read(|data| data.airport(id)).await
    }
}

#[object]
impl Stand {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?.read(|data| data.stand_id(id)).await?;
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    #[growl(field, batch)]
    async fn airport(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.stand_airport(id))
            .await
    }
}

#[object]
impl Aircraft {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?
            .read(|data| data.aircraft_id(id))
            .await?;
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    #[growl(field, batch)]
    async fn home(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.aircraft_home(id))
            .await
    }
}

#[object]
impl Person {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?.read(|data| data.person_id(id)).await?;
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    #[growl(field, batch)]
    async fn base(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError> {
        let id = self.id;
        Store::current(ctx)?.read(|data| data.person_base(id)).await
    }
}

#[object]
impl Movement {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?
            .read(|data| data.movement_id(id))
            .await?;
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    #[growl(field, batch)]
    async fn flight(&self, ctx: &Ctx<'_>) -> Result<Flight, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.movement_flight(id))
            .await
    }

    #[growl(field, batch)]
    async fn stand(&self, ctx: &Ctx<'_>) -> Result<Stand, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.movement_stand(id))
            .await
    }
}

#[object]
impl Flight {
    #[growl(wire)]
    async fn resolve(ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Store::current(ctx)?.read(|data| data.flight_id(id)).await?;
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    #[growl(field, batch)]
    async fn aircraft(&self, ctx: &Ctx<'_>) -> Result<Aircraft, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.flight_aircraft(id))
            .await
    }

    #[growl(field, batch)]
    async fn origin(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.flight_origin(id))
            .await
    }

    #[growl(field, batch)]
    async fn destination(&self, ctx: &Ctx<'_>) -> Result<Airport, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.flight_destination(id))
            .await
    }

    #[growl(field)]
    async fn crew(&self, ctx: &Ctx<'_>) -> Result<Vec<Result<Person, ExecError>>, ExecError> {
        let id = self.id;
        Store::current(ctx)?.read(|data| data.crew(ctx, id)).await
    }

    #[growl(field)]
    async fn movements(&self, ctx: &Ctx<'_>) -> Result<Vec<Movement>, ExecError> {
        let id = self.id;
        Store::current(ctx)?
            .read(|data| data.movements(ctx, id))
            .await
    }
}

#[object]
impl Board {
    #[growl(wire)]
    async fn resolve(_ctx: &Ctx<'_>, id: i64) -> Result<Self, ExecError> {
        Ok(Self {
            id,
            ..Self::default()
        })
    }

    async fn pulse(&self, ctx: &Ctx<'_>) -> Result<i64, ExecError> {
        ctx.watch(PULSE);
        Ok(Store::current(ctx)?.write(|data| data.tick()).await)
    }

    #[growl(field, bounded = 12)]
    async fn open(&self, ctx: &Ctx<'_>) -> Result<Vec<Flight>, ExecError> {
        Store::current(ctx)?.read(|data| data.open(ctx)).await
    }
}

#[object]
impl Flights {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Flight, ExecError> {
        Store::current(ctx)?.read(|data| data.flight(id)).await
    }

    async fn by_ident(&self, ctx: &Ctx<'_>, ident: String) -> Result<Flight, ExecError> {
        Store::current(ctx)?
            .read(|data| data.by_ident(&ident))
            .await
    }

    #[growl(bounded = 12)]
    async fn search(
        &self,
        ctx: &Ctx<'_>,
        q: String,
        #[growl(default = 8)] limit: i64,
    ) -> Result<Vec<Flight>, ExecError> {
        Store::current(ctx)?
            .read(|data| data.search(ctx, &q, limit))
            .await
    }
}

#[object]
impl Fleet {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Aircraft, ExecError> {
        Store::current(ctx)?.read(|data| data.aircraft(id)).await
    }

    #[growl(bounded = 4)]
    async fn types(&self, ctx: &Ctx<'_>) -> Result<Vec<TypeCard>, ExecError> {
        Store::current(ctx)?.read(|data| data.types(ctx)).await
    }
}

#[object]
impl Airports {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Airport, ExecError> {
        Store::current(ctx)?.read(|data| data.airport(id)).await
    }

    async fn by_code(&self, ctx: &Ctx<'_>, code: String) -> Result<Airport, ExecError> {
        Store::current(ctx)?.read(|data| data.by_code(&code)).await
    }
}

#[object]
impl People {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Person, ExecError> {
        Store::current(ctx)?.read(|data| data.person(id)).await
    }
}

#[object]
impl Stands {
    #[growl(batch)]
    async fn get(&self, ctx: &Ctx<'_>, id: i64) -> Result<Stand, ExecError> {
        Store::current(ctx)?.read(|data| data.stand(id)).await
    }
}

#[object]
impl Tape {
    async fn lines(&self, ctx: &Ctx<'_>) -> Result<Vec<TapeLine>, ExecError> {
        ctx.watch(BOARD_TOPIC);
        Store::current(ctx)?.read(|data| data.lines(ctx)).await
    }
}

#[object]
impl Desk {
    async fn board(&self, ctx: &Ctx<'_>) -> Result<Board, ExecError> {
        Store::current(ctx)?.read(|data| data.board()).await
    }

    async fn pulse(&self, ctx: &Ctx<'_>) -> Result<i64, ExecError> {
        ctx.watch(PULSE);
        Ok(Store::current(ctx)?.write(|data| data.tick()).await)
    }

    async fn changed(&self, ctx: &Ctx<'_>) -> Result<i64, ExecError> {
        ctx.watch(BOARD_TOPIC);
        Ok(Store::current(ctx)?.read(|data| data.revision).await)
    }

    #[growl(mutate)]
    async fn file_delay(&self, ctx: &Ctx<'_>, input: DelayInput) -> Result<Flight, ExecError> {
        Store::current(ctx)?
            .write(|data| data.file_delay(input))
            .await
    }

    #[growl(mutate)]
    async fn assign_stand(
        &self,
        ctx: &Ctx<'_>,
        flight_id: i64,
        stand_id: i64,
    ) -> Result<Flight, ExecError> {
        Store::current(ctx)?
            .write(|data| data.assign_stand(flight_id, stand_id))
            .await
    }
}

#[object(root)]
impl Root {
    async fn flights(&self, _ctx: &Ctx<'_>) -> Flights {
        Flights
    }

    async fn fleet(&self, _ctx: &Ctx<'_>) -> Fleet {
        Fleet
    }

    async fn airports(&self, _ctx: &Ctx<'_>) -> Airports {
        Airports
    }

    async fn people(&self, _ctx: &Ctx<'_>) -> People {
        People
    }

    async fn stands(&self, _ctx: &Ctx<'_>) -> Stands {
        Stands
    }

    async fn desk(&self, _ctx: &Ctx<'_>) -> Desk {
        Desk
    }

    async fn tape(&self, _ctx: &Ctx<'_>) -> Tape {
        Tape
    }
}

/// In-memory ramp. Methods load one row. The executor walks the selection.
pub struct Tower {
    store: Arc<Store>,
    schema: Schema,
    idempotency: MemoryIdempotency,
    notifier: MemoryNotifier,
    config: ExecConfig,
}

struct Store {
    data: Mutex<Data>,
    reads: std::sync::atomic::AtomicU32,
}

struct Data {
    airports: Vec<Airport>,
    stands: Vec<StandRow>,
    aircraft: Vec<AircraftRow>,
    people: Vec<PersonRow>,
    flights: Vec<FlightRow>,
    movements: Vec<MovementRow>,
    tape: Vec<TapeLine>,
    pulse: i64,
    revision: i64,
    now: i64,
    next_movement: i64,
    notifier: MemoryNotifier,
}

#[derive(Clone)]
struct StandRow {
    stand: Stand,
    airport_id: i64,
}

#[derive(Clone)]
struct AircraftRow {
    aircraft: Aircraft,
    home_id: i64,
}

#[derive(Clone)]
struct PersonRow {
    person: Person,
    base_id: i64,
}

struct FlightRow {
    id: i64,
    ident: String,
    phase: PhaseKind,
    aircraft_id: i64,
    origin_id: i64,
    destination_id: i64,
    crew: Vec<Option<i64>>,
    plan: Vec<u8>,
    pax: i64,
    slipped: i64,
    manifest: Vec<String>,
    note: Option<String>,
}

enum PhaseKind {
    Scheduled {
        departs: i64,
    },
    Boarding {
        stand_id: i64,
        started: i64,
    },
    Airborne {
        altitude: i64,
        eta: i64,
        position: Geo,
    },
    Diverted {
        airport_id: i64,
        reason: String,
    },
    Arrived {
        actual: i64,
    },
}

struct MovementRow {
    id: i64,
    at: i64,
    note: String,
    flight_id: i64,
    stand_id: i64,
}

impl Tower {
    pub fn sample() -> Self {
        let notifier = MemoryNotifier::new();
        let schema = growler::registered_schema(&Limits::new()).expect("code-first schema");
        Self {
            store: Arc::new(Store {
                data: Mutex::new(Data::sample(notifier.clone())),
                reads: std::sync::atomic::AtomicU32::new(0),
            }),
            schema,
            idempotency: MemoryIdempotency::default(),
            notifier,
            config: ExecConfig::default(),
        }
    }

    pub fn max_invocations(&self) -> u32 {
        self.config.max_invocations
    }

    pub fn notifier(&self) -> MemoryNotifier {
        self.notifier.clone()
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    pub async fn nudge(&self) {
        self.store.write(Data::nudge).await;
    }

    pub async fn run(
        &self,
        request: &Request,
        checked: &CheckedSelection,
        identity: &Identity,
        budget: &std::sync::Arc<growler::exec::Budget>,
    ) -> (Response, Vec<Vec<u8>>) {
        let mut engine = Engine::new(
            self.schema.clone(),
            Gate(Arc::clone(&self.store)),
            DenyFields::new(["manifest", "certificate"]),
            self.idempotency.clone(),
            self.config,
        );
        let response = engine.execute(request, checked, identity, budget).await;
        (response, engine.topics().to_vec())
    }
}

impl Store {
    fn current(ctx: &Ctx<'_>) -> Result<Arc<Self>, ExecError> {
        ctx.data()
    }

    async fn read<T>(&self, body: impl FnOnce(&Data) -> T) -> T {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let data = self.data.lock().await;
        body(&data)
    }

    #[allow(dead_code)]
    pub fn reads(&self) -> u32 {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    async fn write<T>(&self, body: impl FnOnce(&mut Data) -> T) -> T {
        let mut data = self.data.lock().await;
        body(&mut data)
    }
}

struct Gate(Arc<Store>);

impl Resolve for Gate {
    async fn resolve(&mut self, call: &FieldCall) -> Result<growler::exec::Output, ExecError> {
        let store = Arc::clone(&self.0);
        growler::exec::scope(vec![store], growler::exec::dispatch(call)).await
    }

    async fn resolve_batch(
        &mut self,
        calls: &[FieldCall],
    ) -> Vec<Result<growler::exec::Output, ExecError>> {
        let store = Arc::clone(&self.0);
        // One store lock for the group. `@batch` does not generate a loader;
        // this is the embedder's batch function.
        store
            .read(|data| {
                calls
                    .iter()
                    .map(|call| data.batch_output(call))
                    .collect::<Vec<_>>()
            })
            .await
    }
}

impl Airport {
    fn row(id: i64, code: &str, city: &str, summary: &str, wind_kt: i64, ceiling_ft: i64) -> Self {
        Self {
            id,
            code: code.into(),
            city: city.into(),
            weather: Weather {
                summary: summary.into(),
                wind_kt,
                ceiling_ft,
            },
        }
    }
}

impl StandRow {
    fn new(id: i64, code: &str, kind: StandKind, airport_id: i64) -> Self {
        Self {
            stand: Stand {
                id,
                code: code.into(),
                kind,
            },
            airport_id,
        }
    }
}

impl AircraftRow {
    fn new(id: i64, tail: &str, name: &str, seats: i64, range_nm: i64, home_id: i64) -> Self {
        Self {
            aircraft: Aircraft {
                id,
                tail: tail.into(),
                r#type: TypeCard {
                    name: name.into(),
                    seats,
                    range_nm,
                },
            },
            home_id,
        }
    }
}

impl PersonRow {
    fn new(id: i64, name: &str, role: Role, base_id: i64) -> Self {
        Self {
            person: Person {
                id,
                name: name.into(),
                role,
                certificate: format!("CERT-{id}").into_bytes(),
            },
            base_id,
        }
    }
}

impl MovementRow {
    fn new(id: i64, at: i64, note: &str, flight_id: i64, stand_id: i64) -> Self {
        Self {
            id,
            at,
            note: note.into(),
            flight_id,
            stand_id,
        }
    }
}

impl Data {
    fn sample(notifier: MemoryNotifier) -> Self {
        Self {
            airports: vec![
                Airport::row(1, "SFO", "San Francisco", "fog", 12, 400),
                Airport::row(2, "JFK", "New York", "clear", 8, 25_000),
                Airport::row(3, "ORD", "Chicago", "wind", 22, 3_000),
                Airport::row(4, "DEN", "Denver", "snow", 15, 800),
            ],
            stands: vec![
                StandRow::new(1, "A12", StandKind::Gate, 1),
                StandRow::new(2, "A14", StandKind::Gate, 1),
                StandRow::new(3, "B4", StandKind::Gate, 2),
                StandRow::new(4, "C2", StandKind::Remote, 3),
                StandRow::new(5, "H1", StandKind::Hangar, 4),
            ],
            aircraft: vec![
                AircraftRow::new(1, "N12345", "A320", 186, 3_300, 1),
                AircraftRow::new(2, "N67890", "B738", 178, 3_100, 3),
                AircraftRow::new(3, "N24680", "E175", 76, 2_200, 4),
            ],
            people: vec![
                PersonRow::new(1, "Ada Lovelace", Role::Captain, 1),
                PersonRow::new(2, "Grace Hopper", Role::FirstOfficer, 2),
                PersonRow::new(3, "Margaret Hamilton", Role::Cabin, 1),
                PersonRow::new(4, "Katherine Johnson", Role::Captain, 4),
            ],
            flights: vec![
                FlightRow {
                    id: 1,
                    ident: "UA100".into(),
                    phase: PhaseKind::Boarding {
                        stand_id: 1,
                        started: NOW - 20 * MINUTE,
                    },
                    aircraft_id: 1,
                    origin_id: 1,
                    destination_id: 2,
                    crew: vec![Some(1), Some(2), Some(3)],
                    plan: b"OFP-UA100".to_vec(),
                    pax: 142,
                    slipped: 0,
                    manifest: vec!["Ada P".into(), "Grace P".into()],
                    note: Some("gate hold".into()),
                },
                FlightRow {
                    id: 2,
                    ident: "UA200".into(),
                    phase: PhaseKind::Airborne {
                        altitude: 35_000,
                        eta: NOW + 60 * MINUTE,
                        position: Geo {
                            lat: 41.5,
                            lon: -97.5,
                        },
                    },
                    aircraft_id: 2,
                    origin_id: 3,
                    destination_id: 4,
                    crew: vec![Some(2), None, Some(4)],
                    plan: b"OFP-UA200".to_vec(),
                    pax: 160,
                    slipped: 10,
                    manifest: vec!["Grace P".into()],
                    note: None,
                },
                FlightRow {
                    id: 3,
                    ident: "UA300".into(),
                    phase: PhaseKind::Arrived {
                        actual: NOW - 120 * MINUTE,
                    },
                    aircraft_id: 3,
                    origin_id: 4,
                    destination_id: 1,
                    crew: vec![Some(4), Some(3)],
                    plan: b"OFP-UA300".to_vec(),
                    pax: 70,
                    slipped: 0,
                    manifest: vec!["Katherine P".into()],
                    note: Some("in".into()),
                },
                FlightRow {
                    id: 4,
                    ident: "UA400".into(),
                    phase: PhaseKind::Scheduled {
                        departs: NOW + 90 * MINUTE,
                    },
                    aircraft_id: 1,
                    origin_id: 2,
                    destination_id: 1,
                    crew: vec![Some(1), Some(2)],
                    plan: b"OFP-UA400".to_vec(),
                    pax: 0,
                    slipped: 0,
                    manifest: Vec::new(),
                    note: None,
                },
                FlightRow {
                    id: 5,
                    ident: "UA500".into(),
                    phase: PhaseKind::Diverted {
                        airport_id: 4,
                        reason: "weather".into(),
                    },
                    aircraft_id: 2,
                    origin_id: 1,
                    destination_id: 3,
                    crew: vec![Some(1), Some(3)],
                    plan: b"OFP-UA500".to_vec(),
                    pax: 151,
                    slipped: 40,
                    manifest: vec!["Ada P".into()],
                    note: Some("divert".into()),
                },
            ],
            movements: vec![
                MovementRow::new(1, NOW, "hold", 1, 1),
                MovementRow::new(2, NOW - 5 * MINUTE, "taxi", 1, 1),
                MovementRow::new(3, NOW - 10 * MINUTE, "push", 1, 1),
                MovementRow::new(4, NOW - 15 * MINUTE, "divert", 5, 1),
                MovementRow::new(5, NOW - 20 * MINUTE, "filed", 4, 3),
                MovementRow::new(6, NOW - 30 * MINUTE, "airborne", 2, 4),
                MovementRow::new(7, NOW - 120 * MINUTE, "in", 3, 5),
            ],
            tape: Vec::new(),
            pulse: 0,
            revision: 0,
            now: NOW,
            next_movement: 10,
            notifier,
        }
    }

    fn board(&self) -> Result<Board, ExecError> {
        Ok(Board {
            id: BOARD_ID,
            now: self.now,
        })
    }

    fn tick(&mut self) -> i64 {
        self.pulse += 1;
        self.pulse
    }

    fn open(&self, ctx: &Ctx<'_>) -> Result<Vec<Flight>, ExecError> {
        self.charge(ctx, self.flights.len() as u32)?;
        let items = self
            .flights
            .iter()
            .map(|row| self.flight(row.id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    }

    fn flight(&self, id: i64) -> Result<Flight, ExecError> {
        let row = self.flight_row(id)?;
        Ok(Flight {
            id: row.id,
            ident: row.ident.clone(),
            phase: self.phase(&row.phase)?,
            plan: row.plan.clone(),
            pax: row.pax,
            slipped: row.slipped,
            manifest: row.manifest.clone(),
            note: row.note.clone(),
        })
    }

    fn by_ident(&self, ident: &str) -> Result<Flight, ExecError> {
        let id = self
            .flights
            .iter()
            .find(|row| row.ident == ident)
            .map(|row| row.id)
            .ok_or_else(|| Data::missing("flight"))?;
        self.flight(id)
    }

    fn search(&self, ctx: &Ctx<'_>, q: &str, limit: i64) -> Result<Vec<Flight>, ExecError> {
        if limit < 0 {
            return Err(ExecError::new(ErrorCode::BadRequest, "limit"));
        }
        self.charge(ctx, self.flights.len() as u32)?;
        // A wire window is applied once by the engine. `limit` only caps the
        // full result when the caller did not send `$at` / `$slice`.
        let cap = match ctx.window() {
            Window::At(_) | Window::Slice { .. } => LIST_BOUND,
            Window::All { bound } => usize::try_from(limit)
                .unwrap_or(0)
                .min(usize::try_from(bound).unwrap_or(0))
                .min(LIST_BOUND),
            Window::Scalar => 0,
        };
        let items = self
            .flights
            .iter()
            .filter(|row| self.matches(q, row))
            .take(cap)
            .map(|row| self.flight(row.id))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(items)
    }

    fn aircraft(&self, id: i64) -> Result<Aircraft, ExecError> {
        self.aircraft
            .iter()
            .find(|row| row.aircraft.id == id)
            .map(|row| row.aircraft.clone())
            .ok_or_else(|| Data::missing("aircraft"))
    }

    fn types(&self, ctx: &Ctx<'_>) -> Result<Vec<TypeCard>, ExecError> {
        self.charge(ctx, self.aircraft.len() as u32)?;
        let mut seen = Vec::new();
        for row in &self.aircraft {
            if seen
                .iter()
                .any(|card: &TypeCard| card.name == row.aircraft.r#type.name)
            {
                continue;
            }
            seen.push(row.aircraft.r#type.clone());
        }
        Ok(seen)
    }

    fn airport(&self, id: i64) -> Result<Airport, ExecError> {
        self.airports
            .iter()
            .find(|row| row.id == id)
            .cloned()
            .ok_or_else(|| Data::missing("airport"))
    }

    fn by_code(&self, code: &str) -> Result<Airport, ExecError> {
        self.airports
            .iter()
            .find(|row| row.code == code)
            .cloned()
            .ok_or_else(|| Data::missing("airport"))
    }

    fn person(&self, id: i64) -> Result<Person, ExecError> {
        self.people
            .iter()
            .find(|row| row.person.id == id)
            .map(|row| row.person.clone())
            .ok_or_else(|| Data::missing("person"))
    }

    fn stand(&self, id: i64) -> Result<Stand, ExecError> {
        Ok(self.stand_row(id)?.stand.clone())
    }

    fn stand_airport(&self, id: i64) -> Result<Airport, ExecError> {
        let airport_id = self.stand_row(id)?.airport_id;
        self.airport(airport_id)
    }

    fn aircraft_home(&self, id: i64) -> Result<Airport, ExecError> {
        let home_id = self
            .aircraft
            .iter()
            .find(|row| row.aircraft.id == id)
            .map(|row| row.home_id)
            .ok_or_else(|| Data::missing("aircraft"))?;
        self.airport(home_id)
    }

    fn person_base(&self, id: i64) -> Result<Airport, ExecError> {
        let base_id = self
            .people
            .iter()
            .find(|row| row.person.id == id)
            .map(|row| row.base_id)
            .ok_or_else(|| Data::missing("person"))?;
        self.airport(base_id)
    }

    fn movement_flight(&self, id: i64) -> Result<Flight, ExecError> {
        let flight_id = self.movement_row(id)?.flight_id;
        self.flight(flight_id)
    }

    fn movement_stand(&self, id: i64) -> Result<Stand, ExecError> {
        let stand_id = self.movement_row(id)?.stand_id;
        self.stand(stand_id)
    }

    fn flight_aircraft(&self, id: i64) -> Result<Aircraft, ExecError> {
        let aircraft_id = self.flight_row(id)?.aircraft_id;
        self.aircraft(aircraft_id)
    }

    fn flight_origin(&self, id: i64) -> Result<Airport, ExecError> {
        let origin_id = self.flight_row(id)?.origin_id;
        self.airport(origin_id)
    }

    fn flight_destination(&self, id: i64) -> Result<Airport, ExecError> {
        let destination_id = self.flight_row(id)?.destination_id;
        self.airport(destination_id)
    }

    fn crew(&self, ctx: &Ctx<'_>, id: i64) -> Result<Vec<Result<Person, ExecError>>, ExecError> {
        let slots = self.flight_row(id)?.crew.clone();
        let slots = self.page(ctx, slots)?;
        Ok(slots
            .into_iter()
            .map(|slot| self.person_slot(slot))
            .collect())
    }

    fn movements(&self, ctx: &Ctx<'_>, id: i64) -> Result<Vec<Movement>, ExecError> {
        let _ = self.flight_row(id)?;
        let rows = self
            .movements
            .iter()
            .filter(|row| row.flight_id == id)
            .map(|row| Movement {
                id: row.id,
                at: row.at,
                note: row.note.clone(),
            })
            .collect();
        self.page(ctx, rows)
    }

    fn lines(&self, ctx: &Ctx<'_>) -> Result<Vec<TapeLine>, ExecError> {
        self.page(ctx, self.tape.clone())
    }

    fn file_delay(&mut self, input: DelayInput) -> Result<Flight, ExecError> {
        if input.minutes <= 0 || input.minutes > 24 * 60 {
            return Err(ExecError::new(ErrorCode::BadRequest, "minutes"));
        }
        let flight_id = input.flight_id;
        let delta = input.minutes.saturating_mul(MINUTE);
        {
            let row = self.flight_mut(flight_id)?;
            match &mut row.phase {
                PhaseKind::Arrived { .. } => {
                    return Err(ExecError::new(ErrorCode::Conflict, "arrived"));
                }
                PhaseKind::Scheduled { departs } => *departs = departs.saturating_add(delta),
                PhaseKind::Airborne { eta, .. } => *eta = eta.saturating_add(delta),
                PhaseKind::Boarding { .. } | PhaseKind::Diverted { .. } => {}
            }
            row.slipped = row.slipped.saturating_add(input.minutes);
            row.note = Some(input.note);
        }
        let stand_id = self.stand_for(flight_id)?;
        self.push_movement(flight_id, stand_id, format!("delay {}m", input.minutes));
        let ident = self.flight_row(flight_id)?.ident.clone();
        self.record(format!("{ident} delayed {} min", input.minutes));
        self.touch();
        self.flight(flight_id)
    }

    fn assign_stand(&mut self, flight_id: i64, stand_id: i64) -> Result<Flight, ExecError> {
        let stand = self.stand_row(stand_id)?;
        let code = stand.stand.code.clone();
        let airport_id = stand.airport_id;
        let origin = self.flight_row(flight_id)?.origin_id;
        if airport_id != origin {
            return Err(ExecError::new(ErrorCode::Conflict, "stand"));
        }
        {
            let row = self.flight_mut(flight_id)?;
            match &mut row.phase {
                PhaseKind::Boarding { stand_id: slot, .. } => *slot = stand_id,
                _ => return Err(ExecError::new(ErrorCode::Conflict, "phase")),
            }
        }
        self.push_movement(flight_id, stand_id, format!("stand {code}"));
        let ident = self.flight_row(flight_id)?.ident.clone();
        self.record(format!("{ident} moved to gate {code}"));
        self.touch();
        self.flight(flight_id)
    }

    fn nudge(&mut self) {
        let roll = self.roll();
        let changed = match roll % 3 {
            0 => self.nudge_delay(roll),
            1 => self.nudge_wind(roll),
            _ => self.nudge_sky(roll) || self.nudge_wind(roll),
        };
        if changed {
            self.touch();
        }
    }

    fn roll(&self) -> u64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| u64::from(duration.subsec_nanos()))
            .unwrap_or(0);
        nanos ^ (self.revision as u64).wrapping_mul(0x9E37_79B9)
    }

    fn nudge_delay(&mut self, roll: u64) -> bool {
        let ids: Vec<i64> = self
            .flights
            .iter()
            .filter(|row| !matches!(row.phase, PhaseKind::Arrived { .. }))
            .map(|row| row.id)
            .collect();
        if ids.is_empty() {
            return false;
        }
        let flight_id = ids[(roll as usize) % ids.len()];
        let minutes = 2 + i64::try_from(roll % 4).unwrap_or(2);
        let delta = minutes.saturating_mul(MINUTE);
        {
            let Ok(row) = self.flight_mut(flight_id) else {
                return false;
            };
            match &mut row.phase {
                PhaseKind::Arrived { .. } => return false,
                PhaseKind::Scheduled { departs } => *departs = departs.saturating_add(delta),
                PhaseKind::Airborne { eta, .. } => *eta = eta.saturating_add(delta),
                PhaseKind::Boarding { .. } | PhaseKind::Diverted { .. } => {}
            }
            row.slipped = row.slipped.saturating_add(minutes);
            row.note = Some(format!("holding {minutes} min"));
        }
        let stand_id = self.stand_for(flight_id).unwrap_or(1);
        self.push_movement(flight_id, stand_id, format!("delay {minutes}m"));
        let Some(ident) = self.flight_row(flight_id).ok().map(|row| row.ident.clone()) else {
            return false;
        };
        self.record(format!("{ident} delayed {minutes} min"));
        true
    }

    fn nudge_wind(&mut self, roll: u64) -> bool {
        if self.airports.is_empty() {
            return false;
        }
        let index = (roll as usize) % self.airports.len();
        let airport = &mut self.airports[index];
        let step = 3 + i64::try_from(roll % 5).unwrap_or(3);
        let sign = if roll & 8 == 0 { -1 } else { 1 };
        airport.weather.wind_kt = (airport.weather.wind_kt + sign * step).clamp(2, 40);
        airport.weather.ceiling_ft = (airport.weather.ceiling_ft + sign * 200).clamp(200, 30_000);
        if roll % 5 == 0 {
            airport.weather.summary = match airport.weather.summary.as_str() {
                "fog" => "clear",
                "clear" => "wind",
                "wind" => "snow",
                _ => "fog",
            }
            .into();
        }
        let line = format!(
            "{} is {}, wind {} knots",
            airport.city, airport.weather.summary, airport.weather.wind_kt
        );
        self.record(line);
        true
    }

    fn nudge_sky(&mut self, roll: u64) -> bool {
        let Some(row) = self
            .flights
            .iter_mut()
            .find(|row| matches!(row.phase, PhaseKind::Airborne { .. }))
        else {
            return false;
        };
        let ident = row.ident.clone();
        let PhaseKind::Airborne {
            altitude, position, ..
        } = &mut row.phase
        else {
            return false;
        };
        let step = 400 + i64::try_from(roll % 800).unwrap_or(400);
        let sign = if roll & 4 == 0 { -1 } else { 1 };
        *altitude = (*altitude + sign * step).clamp(8_000, 41_000);
        position.lat += if roll & 2 == 0 { 0.1 } else { -0.1 };
        position.lon += 0.2;
        let altitude = *altitude;
        self.record(format!("{ident} is now at {altitude} ft"));
        true
    }

    fn phase(&self, phase: &PhaseKind) -> Result<Phase, ExecError> {
        match phase {
            PhaseKind::Scheduled { departs } => Ok(Phase::Scheduled { departs: *departs }),
            PhaseKind::Boarding { stand_id, started } => Ok(Phase::Boarding {
                stand: self.stand(*stand_id)?,
                started: *started,
            }),
            PhaseKind::Airborne {
                altitude,
                eta,
                position,
            } => Ok(Phase::Airborne {
                altitude: *altitude,
                eta: *eta,
                position: position.clone(),
            }),
            PhaseKind::Diverted { airport_id, reason } => Ok(Phase::Diverted {
                r#to: self.airport(*airport_id)?,
                reason: reason.clone(),
            }),
            PhaseKind::Arrived { actual } => Ok(Phase::Arrived { actual: *actual }),
        }
    }

    fn matches(&self, q: &str, row: &FlightRow) -> bool {
        if q.is_empty() || row.ident.contains(q) {
            return true;
        }
        self.airport_hit(row.origin_id, q)
            || self.airport_hit(row.destination_id, q)
            || match &row.phase {
                PhaseKind::Diverted { airport_id, reason } => {
                    reason.contains(q) || self.airport_hit(*airport_id, q)
                }
                _ => false,
            }
    }

    fn airport_hit(&self, id: i64, q: &str) -> bool {
        self.airports.iter().any(|airport| {
            airport.id == id && (airport.code.contains(q) || airport.city.contains(q))
        })
    }

    fn person_slot(&self, id: Option<i64>) -> Result<Person, ExecError> {
        let Some(id) = id else {
            return Err(Data::missing("person"));
        };
        self.person(id)
    }

    fn stand_for(&self, flight_id: i64) -> Result<i64, ExecError> {
        if let PhaseKind::Boarding { stand_id, .. } = self.flight_row(flight_id)?.phase {
            return Ok(stand_id);
        }
        self.movements
            .iter()
            .find(|row| row.flight_id == flight_id)
            .map(|row| row.stand_id)
            .ok_or_else(|| Data::missing("stand"))
    }

    fn push_movement(&mut self, flight_id: i64, stand_id: i64, note: String) {
        let id = self.next_movement;
        self.next_movement += 1;
        self.movements.insert(
            0,
            MovementRow::new(id, self.now, &note, flight_id, stand_id),
        );
    }

    fn record(&mut self, text: String) {
        self.tape.insert(0, TapeLine { at: self.now, text });
        self.tape.truncate(40);
    }

    fn touch(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.notifier.notify(BOARD_TOPIC);
    }

    fn flight_id(&self, id: i64) -> Result<i64, ExecError> {
        let _ = self.flight_row(id)?;
        Ok(id)
    }

    fn stand_id(&self, id: i64) -> Result<i64, ExecError> {
        let _ = self.stand_row(id)?;
        Ok(id)
    }

    fn aircraft_id(&self, id: i64) -> Result<i64, ExecError> {
        let _ = self.aircraft(id)?;
        Ok(id)
    }

    fn person_id(&self, id: i64) -> Result<i64, ExecError> {
        let _ = self.person(id)?;
        Ok(id)
    }

    fn movement_id(&self, id: i64) -> Result<i64, ExecError> {
        let _ = self.movement_row(id)?;
        Ok(id)
    }

    fn flight_row(&self, id: i64) -> Result<&FlightRow, ExecError> {
        self.flights
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| Data::missing("flight"))
    }

    fn flight_mut(&mut self, id: i64) -> Result<&mut FlightRow, ExecError> {
        self.flights
            .iter_mut()
            .find(|row| row.id == id)
            .ok_or_else(|| Data::missing("flight"))
    }

    fn stand_row(&self, id: i64) -> Result<&StandRow, ExecError> {
        self.stands
            .iter()
            .find(|row| row.stand.id == id)
            .ok_or_else(|| Data::missing("stand"))
    }

    fn movement_row(&self, id: i64) -> Result<&MovementRow, ExecError> {
        self.movements
            .iter()
            .find(|row| row.id == id)
            .ok_or_else(|| Data::missing("movement"))
    }

    /// Window an unbounded list. `@bounded` lists return the full result; the engine applies `$at` / `$slice` once.
    fn page<T>(&self, ctx: &Ctx<'_>, items: Vec<T>) -> Result<Vec<T>, ExecError> {
        self.charge_window(ctx)?;
        let (start, end) = Self::bounds(ctx.window(), items.len())?;
        Ok(items.into_iter().skip(start).take(end - start).collect())
    }

    fn charge(&self, ctx: &Ctx<'_>, rows: u32) -> Result<(), ExecError> {
        if rows == 0 {
            return Ok(());
        }
        ctx.spend(rows)
    }

    fn batch_output(&self, call: &FieldCall) -> Result<Output, ExecError> {
        let entity_id = match call.parent() {
            Parent::Entity { id, .. } => id.as_int(),
            Parent::Scope(_) | Parent::Root => call.arg("id").and_then(|value| value.as_int()),
        };
        let id = entity_id.unwrap_or(0);
        let ty = match call.parent() {
            Parent::Scope(ty) | Parent::Entity { ty, .. } => ty.as_str(),
            Parent::Root => "",
        };
        match (ty, call.field_name()) {
            ("Flights", "get") => Ok(Fill::fill(&self.flight(id)?)),
            ("Fleet", "get") => Ok(Fill::fill(&self.aircraft(id)?)),
            ("Airports", "get") => Ok(Fill::fill(&self.airport(id)?)),
            ("People", "get") => Ok(Fill::fill(&self.person(id)?)),
            ("Stands", "get") => Ok(Fill::fill(&self.stand(id)?)),
            ("Flight", "origin") => Ok(Fill::fill(&self.flight_origin(id)?)),
            ("Flight", "destination") => Ok(Fill::fill(&self.flight_destination(id)?)),
            ("Flight", "aircraft") => Ok(Fill::fill(&self.flight_aircraft(id)?)),
            ("Movement", "stand") => Ok(Fill::fill(&self.movement_stand(id)?)),
            ("Movement", "flight") => Ok(Fill::fill(&self.movement_flight(id)?)),
            ("Stand", "airport") => Ok(Fill::fill(&self.stand_airport(id)?)),
            ("Aircraft", "home") => Ok(Fill::fill(&self.aircraft_home(id)?)),
            ("Person", "base") => Ok(Fill::fill(&self.person_base(id)?)),
            _ => Err(ExecError::new(
                ErrorCode::Internal,
                "batch field is not loaded in one read",
            )),
        }
    }

    fn charge_window(&self, ctx: &Ctx<'_>) -> Result<(), ExecError> {
        let rows = match ctx.window() {
            Window::At(_) => 1,
            Window::Slice { start, end } => {
                u32::try_from(end.saturating_sub(start)).unwrap_or(u32::MAX)
            }
            Window::All { bound } => bound,
            Window::Scalar => 0,
        };
        self.charge(ctx, rows)
    }

    fn missing(what: &'static str) -> ExecError {
        ExecError::new(ErrorCode::NotFound, what)
    }

    fn bounds(window: Window, len: usize) -> Result<(usize, usize), ExecError> {
        match window {
            Window::At(index) => {
                let index = usize::try_from(index).unwrap_or(usize::MAX);
                if index >= len {
                    return Ok((0, 0));
                }
                Ok((index, index + 1))
            }
            Window::Slice { start, end } => {
                let start = usize::try_from(start).unwrap_or(usize::MAX);
                let end = usize::try_from(end).unwrap_or(usize::MAX);
                if start >= len || start >= end {
                    return Ok((0, 0));
                }
                Ok((start, end.min(len)))
            }
            Window::All { bound } => {
                if len > usize::try_from(bound).unwrap_or(usize::MAX) {
                    return Err(ExecError::new(ErrorCode::Internal, "bounded list"));
                }
                Ok((0, len))
            }
            Window::Scalar => Err(ExecError::new(ErrorCode::Internal, "list window")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_first_schema_parses() {
        let source = growler::exec::schema_source();
        assert!(source.contains("fileDelay"), "{source}");
        assert!(source.contains("@mutate"), "{source}");
        assert!(source.contains("@batch"), "{source}");
        assert!(source.contains("$root"), "{source}");
        growler::registered_schema(&Limits::new())
            .unwrap_or_else(|error| panic!("{error}\n{source}"));
    }

    #[tokio::test]
    async fn bounded_windows_are_applied_once() {
        let tower = Tower::sample();
        let identity = Identity::Caller(growler::exec::Caller::new("example").unwrap());
        let budget = growler::exec::Budget::new(tower.max_invocations());
        let search = run_json(
            &tower,
            &identity,
            &budget,
            r#"{
                "v": 1,
                "id": "slice",
                "$root": {
                    "flights": {
                        "search": {
                            "$args": { "q": "UA", "limit": 1 },
                            "$slice": [1, 3],
                            "ident": true
                        }
                    }
                }
            }"#,
        )
        .await;
        assert!(search.contains("UA200"), "{search}");
        assert!(search.contains("UA300"), "{search}");
        assert!(!search.contains("UA100"), "{search}");
        let open = run_json(
            &tower,
            &identity,
            &budget,
            r#"{
                "v": 1,
                "id": "open",
                "$root": {
                    "desk": {
                        "board": {
                            "open": { "$slice": [1, 3], "ident": true }
                        }
                    }
                }
            }"#,
        )
        .await;
        assert!(open.contains("UA200"), "{open}");
        assert!(open.contains("UA300"), "{open}");
        assert!(!open.contains("UA100"), "{open}");
    }

    async fn run_json(
        tower: &Tower,
        identity: &Identity,
        budget: &std::sync::Arc<growler::exec::Budget>,
        json: &str,
    ) -> String {
        let codec = growler::wire::Codec::new(Limits::new());
        let value = json_wire(&serde_json::from_str(json).unwrap());
        let bytes = codec.encode_value(&value).unwrap();
        let request = codec.decode_request(&bytes).unwrap();
        let checked = growler::wire::SelectionChecker::new(tower.schema())
            .check(&request)
            .unwrap();
        let (response, _) = tower.run(&request, &checked, identity, budget).await;
        format!("{:?}", response.data())
    }

    fn json_wire(value: &serde_json::Value) -> growler::wire::WireValue {
        use growler::wire::WireValue;
        match value {
            serde_json::Value::Null => WireValue::Null,
            serde_json::Value::Bool(value) => WireValue::Bool(*value),
            serde_json::Value::Number(value) => WireValue::Int(value.as_i64().unwrap()),
            serde_json::Value::String(value) => WireValue::Text(value.clone()),
            serde_json::Value::Array(items) => {
                WireValue::Array(items.iter().map(json_wire).collect())
            }
            serde_json::Value::Object(map) => WireValue::Map(
                map.iter()
                    .map(|(key, value)| (key.clone(), json_wire(value)))
                    .collect(),
            ),
        }
    }
}
