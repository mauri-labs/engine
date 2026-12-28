//! Deterministic car and boat boarding against sector residency and session time.

use std::env;
use std::process;

use engine_interaction::vehicle::boarding::{Boarding, Config, Mode};
use engine_interaction::vehicle::landing::Access;
use engine_interaction::vehicle::Pose;
use engine_streaming::sectors::{SectorCell, SectorCommand, SectorPlanner, SectorPolicy};
use engine_time::{SessionClock, DT};
use glam::Vec2;

const NS_STEP: u64 = 16_666_667;
const START: Pose = Pose {
    x: 4.,
    z: 4.,
    yaw: 0.,
};
const SPEED: f32 = 2.4;
const HOLD_TICKS: u32 = 8;
const MISSING: SectorCell = SectorCell { x: 0, z: 1 };
const ACTOR_CAR: u32 = 1;
const ACTOR_BOAT: u32 = 2;
const MAX_TICKS: u32 = 800;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Action::Help) => {
            print!("{}", usage());
        }
        Ok(Action::Run) => match load_speed(&args).and_then(play) {
            Ok(outcome) => println!("{}", outcome.to_json()),
            Err(error) => {
                println!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(&error));
                process::exit(1);
            }
        },
        Err(error) => {
            eprintln!("{error}");
            eprint!("{}", usage());
            process::exit(2);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Help,
    Run,
}

fn usage() -> &'static str {
    "Usage: portable [--help | --scene speed.txt]\n\
     Run the deterministic car and boat boarding scenario.\n\
     Prints one JSON object on stdout. Exit 1 on invariant failure.\n\
     \n\
       portable          run the scenario\n\
       portable --help   print this help\n\
       portable -h       print this help\n"
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    match args {
        [] => Ok(Action::Run),
        [flag, _] if flag == "--scene" => Ok(Action::Run),
        [flag] if flag == "--help" || flag == "-h" => Ok(Action::Help),
        [flag] => Err(format!("unknown argument: {flag}")),
        _ => Err("too many arguments".into()),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct VehicleReport {
    kind: &'static str,
    actor: u32,
    seat: usize,
    walk_y: f32,
    ride_y: f32,
    drive_dz: f32,
    mode: &'static str,
    crew_empty: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct SectorReport {
    missing: [i32; 2],
    held: bool,
    hold_ticks: u32,
    staged_before_tick: bool,
    recovered_tick: u64,
    resumed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Outcome {
    ticks: u64,
    car: VehicleReport,
    boat: VehicleReport,
    sector: SectorReport,
}

impl Outcome {
    fn to_json(&self) -> String {
        format!(
            "{{\"ok\":true,\"ticks\":{},\"car\":{},\"boat\":{},\"sector\":{}}}",
            self.ticks,
            vehicle_json(&self.car),
            vehicle_json(&self.boat),
            format!(
                "{{\"missing\":[{},{}],\"held\":{},\"hold_ticks\":{},\"staged_before_tick\":{},\"recovered_tick\":{},\"resumed\":{}}}",
                self.sector.missing[0],
                self.sector.missing[1],
                self.sector.held,
                self.sector.hold_ticks,
                self.sector.staged_before_tick,
                self.sector.recovered_tick,
                self.sector.resumed
            )
        )
    }
}

fn vehicle_json(v: &VehicleReport) -> String {
    format!(
        "{{\"kind\":\"{}\",\"actor\":{},\"seat\":{},\"walk_y\":{:.4},\"ride_y\":{:.4},\"drive_dz\":{:.4},\"mode\":\"{}\",\"crew_empty\":{}}}",
        v.kind, v.actor, v.seat, v.walk_y, v.ride_y, v.drive_dz, v.mode, v.crew_empty
    )
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

struct Host {
    speed: f32,
    clock: SessionClock,
    now_ns: u64,
    planner: SectorPlanner,
    withhold: bool,
    missing_load: Option<(SectorCell, u32)>,
}

impl Host {
    fn new() -> Result<Self, String> {
        let planner = SectorPlanner::new(policy()).ok_or("invalid sector policy")?;
        let mut host = Self {
            speed: SPEED,
            clock: SessionClock::new(),
            now_ns: 0,
            planner,
            withhold: true,
            missing_load: None,
        };
        let anchor = host.clock.advance(0);
        if anchor.steps != 0 || anchor.skipped != 0 {
            return Err("session clock must anchor on the first sample".into());
        }
        host.install(START)?;
        Ok(host)
    }

    fn step_clock(&mut self) -> Result<u64, String> {
        self.now_ns = self.now_ns.saturating_add(NS_STEP);
        let batch = self.clock.advance(self.now_ns);
        if batch.steps != 1 || batch.skipped != 0 {
            return Err(format!(
                "expected one session step, got steps={} skipped={}",
                batch.steps, batch.skipped
            ));
        }
        Ok(self.clock.tick())
    }

    fn install(&mut self, pose: Pose) -> Result<(), String> {
        let mut pos = xz(pose);
        if self.planner.allow_at(pos) {
            return Ok(());
        }
        if !self.planner.teleport(pos) && !self.planner.plan(pos, Vec2::ZERO, &[]) {
            return Err("sector plan rejected the start pose".into());
        }
        for _ in 0..64 {
            self.service_loads();
            self.planner.tick();
            pos = xz(pose);
            if !self.planner.plan(pos, Vec2::ZERO, &[]) {
                return Err("sector replan failed during install".into());
            }
            if self.planner.allow_at(pos) {
                return Ok(());
            }
        }
        Err("start pose never gained sector support".into())
    }

    fn service_loads(&mut self) {
        while let Some(command) = self.planner.next() {
            if let SectorCommand::Load { cell, generation } = command {
                if self.withhold && cell == MISSING {
                    self.missing_load = Some((cell, generation));
                } else {
                    self.planner.ready(cell, generation, true);
                }
            }
        }
    }

    fn plan_motion(&mut self, pose: Pose, velocity: Vec2) -> Result<(), String> {
        if !self.planner.plan(xz(pose), velocity, &[]) {
            return Err("sector plan rejected motion".into());
        }
        self.service_loads();
        Ok(())
    }
}

fn policy() -> SectorPolicy {
    SectorPolicy {
        origin: Vec2::ZERO,
        cell: 8.,
        footprint: 0.4,
        speed: 3.,
        latency: 0.25,
        braking: 12.,
        max_cells: 24,
        max_pending: 4,
    }
}

fn access() -> Access {
    Access {
        half_width: 0.8,
        half_length: 1.6,
        margin: 0.42,
        reach: 1.12,
    }
}

fn xz(pose: Pose) -> Vec2 {
    Vec2::new(pose.x, pose.z)
}

fn open(_: [f32; 4]) -> bool {
    true
}

fn hull_side(pose: Pose, sign: f32) -> [f32; 2] {
    let reach = access().half_width + access().margin;
    pose.local(sign * reach, 0.)
}

fn stand(xz: [f32; 2], y: f32) -> [f32; 4] {
    [xz[0], y, xz[1], 0.]
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Walk => "Walk",
        Mode::Board => "Board",
        Mode::Ride => "Ride",
        Mode::Exit => "Exit",
    }
}

fn load_speed(args: &[String]) -> Result<f32, String> {
    use std::io::Read;
    let Some(path) = args.get(1) else {
        return Ok(SPEED);
    };
    let mut data = String::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(33).read_to_string(&mut data))
        .map_err(|e| e.to_string())?;
    data.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| data.len() <= 32 && (1.0..=3.0).contains(v))
        .ok_or_else(|| "expected speed within 1..3 m/s".into())
}

#[cfg(feature = "checkpoint")]
fn checkpoint(ticks: u64) -> Result<(), String> {
    use engine_persistence::{scoped::SaveKind::LocalProgress, session::SessionSaves};
    let open = |data: Option<&str>| SessionSaves::open("guest", "portable", "dock", "local", data);
    let mut session = open(None)?;
    let value = ticks.to_string();
    session.put(LocalProgress, "time", 1, &value)?;
    let resumed = open(session.pending())?;
    if resumed.read(LocalProgress, "time", 1)?.as_ref() != Some(&value) {
        return Err("checkpoint mismatch".into());
    }
    Ok(())
}

#[cfg(test)]
fn run_scenario() -> Result<Outcome, String> {
    play(SPEED)
}

fn play(speed: f32) -> Result<Outcome, String> {
    let mut host = Host::new()?;
    host.speed = speed;
    let car = run_vehicle(&mut host, false, ACTOR_CAR, true)?;
    host.install(START)?;
    host.withhold = false;
    let boat = run_vehicle(&mut host, true, ACTOR_BOAT, false)?;
    let sector = host_sector_report(&host, &car)?;
    check_invariants(&host, &car, &boat, &sector)?;
    #[cfg(feature = "presentation")]
    presentation::submit(&car.report, &boat.report)
        .map_err(|err| format!("presentation failed: {err:?}"))?;
    #[cfg(feature = "checkpoint")]
    checkpoint(host.clock.tick())?;
    Ok(Outcome {
        ticks: host.clock.tick(),
        car: car.report,
        boat: boat.report,
        sector,
    })
}

struct VehicleRun {
    report: VehicleReport,
    held: bool,
    hold_ticks: u32,
    staged_before_tick: bool,
    recovered_tick: u64,
    resumed: bool,
}

fn host_sector_report(host: &Host, car: &VehicleRun) -> Result<SectorReport, String> {
    if host.missing_load.is_none() && car.hold_ticks == 0 {
        return Err("missing sector was never requested".into());
    }
    Ok(SectorReport {
        missing: [MISSING.x, MISSING.z],
        held: car.held,
        hold_ticks: car.hold_ticks,
        staged_before_tick: car.staged_before_tick,
        recovered_tick: car.recovered_tick,
        resumed: car.resumed,
    })
}

fn run_vehicle(
    host: &mut Host,
    boat: bool,
    actor: u32,
    hold_for_missing: bool,
) -> Result<VehicleRun, String> {
    let config = if boat {
        Config::boat(access())
    } else {
        Config::car(access())
    };
    let walk_y = config.walk_y;
    let ride_y = config.seat_y;
    let mut pose = START;
    let mut boarding =
        Boarding::new(2, pose, config).ok_or("boarding rejected the carrier setup")?;
    let approach = hull_side(pose, 1.);
    let far = [pose.x + 2.4, pose.z];
    if !boarding.join(actor, stand(far, walk_y)) {
        return Err("join failed".into());
    }
    if boarding.mode(actor) != Some(Mode::Walk) {
        return Err("joined actor is not walking".into());
    }
    if !boarding.walk(actor, stand(approach, walk_y), open) {
        return Err("walk to approach failed".into());
    }
    let seat = boarding
        .board(actor, approach, open)
        .ok_or("board claim failed")?;
    if seat != 0 {
        return Err("first rider must take the driver seat".into());
    }
    finish_mode(host, &mut boarding, actor, pose, Mode::Ride)?;

    let drive_from = pose.z;
    let mut held = false;
    let mut hold_ticks = 0u32;
    let mut staged_before_tick = false;
    let mut recovered_tick = 0u64;
    let mut resumed = false;
    let mut recovered = !hold_for_missing;
    let mut hold_z = pose.z;
    let mut resume_from = pose.z;
    let step = host.speed * DT;

    for _ in 0..MAX_TICKS {
        host.step_clock()?;
        host.plan_motion(pose, Vec2::new(0., host.speed))?;
        let next = Pose {
            z: pose.z + step,
            ..pose
        };

        if hold_for_missing && held && !recovered && hold_ticks >= HOLD_TICKS {
            let (cell, generation) = host
                .missing_load
                .ok_or("missing sector load was not issued")?;
            host.planner.ready(cell, generation, true);
            staged_before_tick = !host.planner.active(cell);
            if host.planner.allow(xz(pose), xz(next)) {
                return Err("ready activated movement before planner tick".into());
            }
            host.planner.tick();
            recovered_tick = host.clock.tick();
            if !host.planner.active(cell) {
                return Err("planner tick did not activate the recovered sector".into());
            }
            if !host.planner.allow(xz(pose), xz(next)) {
                return Err("movement still blocked after recovery tick".into());
            }
            recovered = true;
            host.withhold = false;
            resume_from = pose.z;
            if !boarding.tick(DT, pose, open) {
                return Err("boarding tick failed on the recovery tick".into());
            }
            continue;
        }

        host.planner.tick();
        if !host.planner.allow(xz(pose), xz(next)) {
            if !hold_for_missing || recovered {
                return Err("drive blocked after sectors should have been ready".into());
            }
            held = true;
            hold_z = pose.z;
            hold_ticks = hold_ticks.saturating_add(1);
            if !boarding.tick(DT, pose, open) {
                return Err("boarding tick failed while holding".into());
            }
            continue;
        }
        if hold_for_missing && held && !recovered {
            return Err("movement resumed before the missing sector recovered".into());
        }
        pose = next;
        if recovered && hold_for_missing && pose.z > resume_from {
            resumed = true;
        }
        if !boarding.tick(DT, pose, open) {
            return Err("boarding tick failed while driving".into());
        }
        if boarding.mode(actor) != Some(Mode::Ride) {
            return Err("rider left the seat while driving".into());
        }
        let rider = boarding.pose(actor).ok_or("missing rider pose")?;
        if (rider[1] - ride_y).abs() > 1e-4 {
            return Err("riding height drifted from the seat".into());
        }
        if hold_for_missing {
            if recovered && resumed && pose.z >= resume_from + 0.2 {
                break;
            }
        } else if pose.z >= drive_from + 0.36 {
            break;
        }
    }

    if hold_for_missing && !(held && recovered && resumed && (hold_z - pose.z).abs() < 2.) {
        return Err("car drive did not hold, recover, and resume".into());
    }
    if hold_for_missing && hold_ticks < HOLD_TICKS {
        return Err("missing sector did not hold long enough".into());
    }
    if !hold_for_missing && pose.z < drive_from + 0.3 {
        return Err("boat did not drive".into());
    }

    host.step_clock()?;
    host.plan_motion(pose, Vec2::ZERO)?;
    host.planner.tick();
    if !boarding.tick(DT, pose, open) {
        return Err("stop tick failed".into());
    }
    let departures = [hull_side(pose, 1.), hull_side(pose, -1.)];
    if boarding.exit(actor, &departures, open) {
        // A just-stopped carrier should accept exit; if the previous tick still
        // counts as moved, take one more stationary tick.
    } else {
        host.step_clock()?;
        if !boarding.tick(DT, pose, open) {
            return Err("second stop tick failed".into());
        }
        if !boarding.exit(actor, &departures, open) {
            return Err("exit rejected after the carrier stopped".into());
        }
    }
    if boarding.crew().seat(actor) != Some(seat) {
        return Err("exit released the seat before the transition finished".into());
    }
    finish_mode(host, &mut boarding, actor, pose, Mode::Walk)?;
    if boarding.crew().seat(actor).is_some() || !boarding.crew().is_empty() {
        return Err("crew still occupied after exit".into());
    }
    let end = boarding.pose(actor).ok_or("missing pose after exit")?;
    if (end[1] - walk_y).abs() > 1e-3 {
        return Err("exit height did not return to walk or swim height".into());
    }
    let mode = boarding.mode(actor).ok_or("actor disappeared after exit")?;
    Ok(VehicleRun {
        report: VehicleReport {
            kind: if boat { "boat" } else { "car" },
            actor,
            seat,
            walk_y,
            ride_y,
            drive_dz: pose.z - drive_from,
            mode: mode_name(mode),
            crew_empty: boarding.crew().is_empty(),
        },
        held,
        hold_ticks,
        staged_before_tick,
        recovered_tick,
        resumed,
    })
}

fn finish_mode(
    host: &mut Host,
    boarding: &mut Boarding,
    actor: u32,
    pose: Pose,
    want: Mode,
) -> Result<(), String> {
    for _ in 0..64 {
        if boarding.mode(actor) == Some(want) {
            return Ok(());
        }
        host.step_clock()?;
        host.plan_motion(pose, Vec2::ZERO)?;
        host.planner.tick();
        if !boarding.tick(DT, pose, open) {
            return Err("boarding tick failed during a transition".into());
        }
    }
    Err(format!("transition did not reach {}", mode_name(want)))
}

fn check_invariants(
    host: &Host,
    car: &VehicleRun,
    boat: &VehicleRun,
    sector: &SectorReport,
) -> Result<(), String> {
    if car.report.kind != "car" || boat.report.kind != "boat" {
        return Err("vehicle kinds drifted".into());
    }
    if car.report.mode != "Walk" || boat.report.mode != "Walk" {
        return Err("riders must finish walking".into());
    }
    if !car.report.crew_empty || !boat.report.crew_empty {
        return Err("crew must be empty after exit".into());
    }
    if (car.report.walk_y - 0.).abs() > 1e-6 || (boat.report.walk_y + 0.35).abs() > 1e-6 {
        return Err("car and boat walk heights must stay distinct".into());
    }
    if car.report.drive_dz <= 0. || boat.report.drive_dz <= 0. {
        return Err("both carriers must drive forward".into());
    }
    if !sector.held || sector.hold_ticks < HOLD_TICKS {
        return Err("missing sector must hold movement".into());
    }
    if !sector.staged_before_tick || !sector.resumed || sector.recovered_tick == 0 {
        return Err("recovery must happen at a planner tick".into());
    }
    if host.clock.tick() == 0 {
        return Err("session clock never advanced".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_lists_help_and_run() {
        let text = usage();
        assert!(text.contains("Usage: portable"));
        assert!(text.contains("--help"));
        assert_eq!(parse_args(&[]).unwrap(), Action::Run);
        assert_eq!(parse_args(&["--help".into()]).unwrap(), Action::Help);
        assert_eq!(parse_args(&["-h".into()]).unwrap(), Action::Help);
        assert!(parse_args(&["--json".into()]).is_err());
    }

    #[test]
    fn scenario_boards_drives_and_exits_car_and_boat() {
        let outcome = run_scenario().expect("scenario");
        assert_eq!(outcome.car.kind, "car");
        assert_eq!(outcome.boat.kind, "boat");
        assert_eq!(outcome.car.seat, 0);
        assert_eq!(outcome.boat.seat, 0);
        assert_eq!(outcome.car.mode, "Walk");
        assert_eq!(outcome.boat.mode, "Walk");
        assert!(outcome.car.crew_empty && outcome.boat.crew_empty);
        assert!((outcome.car.walk_y - 0.).abs() < 1e-6);
        assert!((outcome.boat.walk_y + 0.35).abs() < 1e-6);
        assert!((outcome.car.ride_y - 0.55).abs() < 1e-6);
        assert!((outcome.boat.ride_y - 0.48).abs() < 1e-6);
        assert!(outcome.car.drive_dz > 0.3);
        assert!(outcome.boat.drive_dz > 0.3);
        assert!(outcome.ticks > 0);
    }

    #[test]
    fn missing_sector_holds_movement_until_tick_recovery() {
        let outcome = run_scenario().expect("scenario");
        assert_eq!(outcome.sector.missing, [0, 1]);
        assert!(outcome.sector.held);
        assert!(outcome.sector.hold_ticks >= HOLD_TICKS);
        assert!(outcome.sector.staged_before_tick);
        assert!(outcome.sector.recovered_tick > 0);
        assert!(outcome.sector.resumed);
        assert!(outcome.sector.recovered_tick <= outcome.ticks);
    }

    #[test]
    fn scenario_is_deterministic_and_machine_readable() {
        let a = run_scenario().expect("first");
        let b = run_scenario().expect("second");
        assert_eq!(a, b);
        let json = a.to_json();
        assert!(json.starts_with("{\"ok\":true"));
        assert!(json.contains("\"car\":"));
        assert!(json.contains("\"boat\":"));
        assert!(json.contains("\"sector\":"));
        assert!(!json.contains('\n'));
    }

    #[test]
    fn cannot_exit_while_the_carrier_is_moving() {
        let mut host = Host::new().unwrap();
        let config = Config::car(access());
        let mut boarding = Boarding::new(2, START, config).unwrap();
        let approach = hull_side(START, 1.);
        assert!(boarding.join(ACTOR_CAR, stand(approach, 0.)));
        assert_eq!(boarding.board(ACTOR_CAR, approach, open), Some(0));
        finish_mode(&mut host, &mut boarding, ACTOR_CAR, START, Mode::Ride).unwrap();
        let moved = Pose {
            z: START.z + SPEED * DT,
            ..START
        };
        assert!(boarding.tick(DT, moved, open));
        let departures = [hull_side(moved, 1.), hull_side(moved, -1.)];
        assert!(!boarding.exit(ACTOR_CAR, &departures, open));
        assert_eq!(boarding.mode(ACTOR_CAR), Some(Mode::Ride));
    }
}

// A headless host does not need graphics. Exercise the same two-slot handoff
// against a CPU destination when enabling the optional presentation adapter.
#[cfg(feature="presentation")]
mod presentation;
