//! Optional local Stockfish analysis. The engine runs as a hidden child process and
//! is downloaded only after the user requests it.

#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};

#[cfg(windows)]
const STOCKFISH_URL: &str = "https://github.com/official-stockfish/Stockfish/releases/download/sf_19/stockfish-windows-x86-64-universal.zip";
#[cfg(windows)]
const STOCKFISH_SHA256: &str = "3c8bf1f9ea66a09350a40df4f632288285ac206d99f33ab5842c408fc30b48a7";

#[derive(Clone, Debug, Default)]
pub(crate) struct AnalysisSnapshot {
    pub(crate) status: String,
    pub(crate) engine_available: bool,
    pub(crate) install_in_progress: bool,
    /// Centipawns from the engine's side-to-move perspective.
    pub(crate) score_cp: Option<i32>,
    pub(crate) mate_in: Option<i32>,
    pub(crate) depth: Option<u32>,
    pub(crate) principal_variation: Vec<String>,
    /// Move-quality keys include the match ID so switching games cannot show stale labels.
    pub(crate) grades: BTreeMap<(i64, usize), MoveGrade>,
    pub(crate) analyzed_match_id: Option<i64>,
    pub(crate) analyzed_ply: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct EngineInfo {
    score_cp: Option<i32>,
    mate_in: Option<i32>,
    depth: Option<u32>,
    principal_variation: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MoveGrade {
    pub(crate) label: &'static str,
    pub(crate) centipawn_loss: i32,
}

#[derive(Clone, Debug)]
struct PositionRequest {
    match_id: i64,
    fen: String,
    ply: usize,
    material_sacrifice: bool,
}

enum EngineCommand {
    Analyze(PositionRequest),
    Shutdown,
}

pub(crate) struct AnalysisController {
    snapshot: Arc<Mutex<AnalysisSnapshot>>,
    command_tx: Option<mpsc::Sender<EngineCommand>>,
    worker: Option<thread::JoinHandle<()>>,
    install_rx: Option<mpsc::Receiver<Result<PathBuf, String>>>,
    installing: bool,
    engine_path: Option<PathBuf>,
    last_requested: Option<(i64, usize)>,
}

impl AnalysisController {
    pub(crate) fn new() -> Self {
        let path = find_engine();
        let mut controller = Self {
            snapshot: Arc::new(Mutex::new(AnalysisSnapshot {
                status: if path.is_some() {
                    "Starting Stockfish...".to_owned()
                } else {
                    "Stockfish is not installed".to_owned()
                },
                engine_available: path.is_some(),
                ..AnalysisSnapshot::default()
            })),
            command_tx: None,
            worker: None,
            install_rx: None,
            installing: false,
            engine_path: path,
            last_requested: None,
        };
        if controller.engine_path.is_some() {
            controller.start_worker();
        }
        controller
    }

    pub(crate) fn snapshot(&self) -> AnalysisSnapshot {
        self.snapshot
            .lock()
            .map(|value| value.clone())
            .unwrap_or_else(|_| AnalysisSnapshot {
                status: "Engine status is unavailable".to_owned(),
                ..AnalysisSnapshot::default()
            })
    }

    pub(crate) fn install(&mut self) {
        if self.installing || self.engine_path.is_some() {
            return;
        }
        self.installing = true;
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.install_in_progress = true;
            snapshot.status = "Downloading Stockfish 19 (~80 MB)...".to_owned();
        }
        let (tx, rx) = mpsc::channel();
        self.install_rx = Some(rx);
        let _ = thread::Builder::new()
            .name("chessrena-stockfish-install".to_owned())
            .spawn(move || {
                let _ = tx.send(download_stockfish());
            });
    }

    pub(crate) fn poll_install(&mut self) {
        let result = self
            .install_rx
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok());
        if let Some(result) = result {
            self.install_rx = None;
            self.installing = false;
            if let Ok(mut snapshot) = self.snapshot.lock() {
                snapshot.install_in_progress = false;
            }
            match result {
                Ok(path) => {
                    self.engine_path = Some(path);
                    if let Ok(mut snapshot) = self.snapshot.lock() {
                        snapshot.engine_available = true;
                    }
                    self.set_status("Stockfish installed; starting engine...");
                    self.start_worker();
                }
                Err(error) => self.set_status(&error),
            }
        }
    }

    pub(crate) fn request_position(
        &mut self,
        match_id: i64,
        fen: String,
        ply: usize,
        material_sacrifice: bool,
    ) {
        if self.last_requested == Some((match_id, ply)) {
            return;
        }
        if let Some(sender) = &self.command_tx {
            if sender
                .send(EngineCommand::Analyze(PositionRequest {
                    match_id,
                    fen,
                    ply,
                    material_sacrifice,
                }))
                .is_ok()
            {
                self.last_requested = Some((match_id, ply));
                self.set_status("Analyzing live position...");
            }
        }
    }

    fn set_status(&self, status: &str) {
        if let Ok(mut snapshot) = self.snapshot.lock() {
            snapshot.status = status.to_owned();
        }
    }

    fn start_worker(&mut self) {
        let Some(path) = self.engine_path.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.command_tx = Some(tx);
        let shared = Arc::clone(&self.snapshot);
        self.worker = thread::Builder::new()
            .name("chessrena-stockfish".to_owned())
            .spawn(move || engine_loop(path, rx, shared))
            .ok();
        if self.worker.is_none() {
            self.set_status("Could not start the Stockfish worker thread");
        }
    }
}

impl Drop for AnalysisController {
    fn drop(&mut self) {
        if let Some(sender) = &self.command_tx {
            let _ = sender.send(EngineCommand::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn find_engine() -> Option<PathBuf> {
    #[cfg(windows)]
    let filename = "stockfish.exe";
    #[cfg(not(windows))]
    let filename = "stockfish";

    if let Some(data) = std::env::var_os("LOCALAPPDATA") {
        let installed = PathBuf::from(data).join("Chessrena").join(filename);
        if installed.is_file() {
            return Some(installed);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|directory| directory.join(filename))
            .find(|path| path.is_file())
    })
}

#[cfg(windows)]
fn download_stockfish() -> Result<PathBuf, String> {
    use std::process::Stdio;

    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "LOCALAPPDATA is not set; cannot install Stockfish".to_owned())?;
    let directory = base.join("Chessrena");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("Could not create the Chessrena app-data folder: {error}"))?;
    let archive = directory.join("stockfish-19.download.zip");
    let extracted = directory.join("stockfish-19-extracted");
    let destination = directory.join("stockfish.exe");
    let script = r#"$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; [Net.ServicePointManager]::SecurityProtocol=[Net.SecurityProtocolType]::Tls12; $zip=$env:CHESSRENA_STOCKFISH_ARCHIVE; $dest=$env:CHESSRENA_STOCKFISH_EXE; $root=$env:CHESSRENA_STOCKFISH_ROOT; try { Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue; Invoke-WebRequest -UseBasicParsing -TimeoutSec 300 -Uri $env:CHESSRENA_STOCKFISH_URL -OutFile $zip; $actual=(Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant(); if ($actual -ne $env:CHESSRENA_STOCKFISH_SHA256) { throw 'Stockfish archive SHA-256 verification failed'; }; Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue; Expand-Archive -LiteralPath $zip -DestinationPath $root -Force; $source=Join-Path (Join-Path $root 'stockfish') 'stockfish-windows-x86-64-universal.exe'; if (-not (Test-Path -LiteralPath $source)) { throw 'Stockfish executable was not found in the verified archive'; }; Copy-Item -LiteralPath $source -Destination $dest -Force; Copy-Item -LiteralPath (Join-Path (Join-Path $root 'stockfish') 'Copying.txt') -Destination (Join-Path (Split-Path $dest) 'Stockfish-COPYING.txt') -Force; Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue; Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue; exit 0 } catch { Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue; Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue; Remove-Item -LiteralPath $dest -Force -ErrorAction SilentlyContinue; exit 1 }"#;
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("CHESSRENA_STOCKFISH_URL", STOCKFISH_URL)
        .env("CHESSRENA_STOCKFISH_SHA256", STOCKFISH_SHA256)
        .env("CHESSRENA_STOCKFISH_ARCHIVE", &archive)
        .env("CHESSRENA_STOCKFISH_ROOT", &extracted)
        .env("CHESSRENA_STOCKFISH_EXE", &destination)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| format!("Could not start the Stockfish download: {error}"))?;
    if !output.status.success() {
        return Err("Stockfish download or SHA-256 verification failed.".to_owned());
    }
    Ok(destination)
}

#[cfg(not(windows))]
fn download_stockfish() -> Result<PathBuf, String> {
    Err("Automatic Stockfish download is supported only on Windows. Install Stockfish and add it to PATH.".to_owned())
}

fn engine_loop(
    path: PathBuf,
    commands: mpsc::Receiver<EngineCommand>,
    shared: Arc<Mutex<AnalysisSnapshot>>,
) {
    let mut process = match spawn_engine(&path) {
        Ok(process) => process,
        Err(error) => {
            set_shared(&shared, format!("Could not launch Stockfish: {error}"));
            return;
        }
    };
    let Some(mut stdin) = process.stdin.take() else {
        set_shared(&shared, "Stockfish input stream is unavailable".to_owned());
        terminate(&mut process);
        return;
    };
    let Some(stdout) = process.stdout.take() else {
        set_shared(&shared, "Stockfish output stream is unavailable".to_owned());
        terminate(&mut process);
        return;
    };
    let (line_tx, line_rx) = mpsc::channel::<String>();
    let _reader = thread::Builder::new()
        .name("chessrena-stockfish-output".to_owned())
        .spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line_tx.send(line).is_err() {
                    break;
                }
            }
        });
    let _ = writeln!(stdin, "uci\nisready");
    let _ = stdin.flush();
    let mut active: Option<PositionRequest> = None;
    let mut pending: Option<PositionRequest> = None;
    let mut stopping = false;
    let mut current_score: Option<EngineInfo> = None;
    let mut evals = HashMap::<(i64, usize), i32>::new();

    loop {
        while let Ok(command) = commands.try_recv() {
            match command {
                EngineCommand::Analyze(request) => {
                    if active.is_some() {
                        pending = Some(request);
                        if !stopping {
                            let _ = writeln!(stdin, "stop");
                            let _ = stdin.flush();
                            stopping = true;
                        }
                    } else {
                        start_position(&mut stdin, request.clone());
                        active = Some(request);
                        current_score = None;
                        stopping = false;
                    }
                }
                EngineCommand::Shutdown => {
                    let _ = writeln!(stdin, "quit");
                    let _ = stdin.flush();
                    terminate(&mut process);
                    return;
                }
            }
        }

        match line_rx.try_recv() {
            Ok(line) if line.starts_with("info ") => {
                if active.is_some() {
                    if let Some(info) = parse_info(&line) {
                        current_score = Some(info.clone());
                        if let (Some(request), Some(cp)) = (active.as_ref(), info.score_cp) {
                            if let Ok(mut snapshot) = shared.lock() {
                                snapshot.score_cp = Some(cp);
                                snapshot.mate_in = info.mate_in;
                                snapshot.depth = info.depth;
                                snapshot.principal_variation = info.principal_variation;
                                snapshot.analyzed_match_id = Some(request.match_id);
                                snapshot.analyzed_ply = Some(request.ply);
                                snapshot.status = "Stockfish analyzing live position".to_owned();
                            }
                        }
                    }
                }
            }
            Ok(line) if line.starts_with("bestmove ") => {
                if let Some(request) = active.take() {
                    if let Some(info) = current_score.take() {
                        let score = info
                            .score_cp
                            .unwrap_or_else(|| mate_score(info.mate_in.unwrap_or(0)));
                        evals.insert((request.match_id, request.ply), score);
                        if request.ply > 0 {
                            if let Some(previous) = evals.get(&(request.match_id, request.ply - 1))
                            {
                                let loss = previous.saturating_add(score);
                                let label = classify_move(loss, request.material_sacrifice);
                                if let Ok(mut snapshot) = shared.lock() {
                                    snapshot.grades.insert(
                                        (request.match_id, request.ply),
                                        MoveGrade {
                                            label,
                                            centipawn_loss: loss,
                                        },
                                    );
                                    snapshot.score_cp = info.score_cp.or(Some(score));
                                    snapshot.mate_in = info.mate_in;
                                    snapshot.depth = info.depth;
                                    snapshot.principal_variation = info.principal_variation;
                                    snapshot.analyzed_match_id = Some(request.match_id);
                                    snapshot.analyzed_ply = Some(request.ply);
                                    snapshot.status = "Live analysis ready".to_owned();
                                }
                            }
                        } else if let Ok(mut snapshot) = shared.lock() {
                            snapshot.score_cp = info.score_cp.or(Some(score));
                            snapshot.mate_in = info.mate_in;
                            snapshot.depth = info.depth;
                            snapshot.principal_variation = info.principal_variation;
                            snapshot.analyzed_match_id = Some(request.match_id);
                            snapshot.analyzed_ply = Some(request.ply);
                            snapshot.status = "Live analysis ready".to_owned();
                        }
                    }
                }
                stopping = false;
                if let Some(request) = pending.take() {
                    start_position(&mut stdin, request.clone());
                    active = Some(request);
                    current_score = None;
                }
            }
            Ok(_) => {}
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                terminate(&mut process);
                return;
            }
        }

        if let Ok(Some(_)) = process.try_wait() {
            set_shared(&shared, "Stockfish exited unexpectedly".to_owned());
            return;
        }
        thread::sleep(Duration::from_millis(12));
    }
}

fn start_position(stdin: &mut impl Write, request: PositionRequest) {
    let _ = writeln!(stdin, "position fen {}", request.fen);
    let _ = writeln!(stdin, "go movetime 250");
    let _ = stdin.flush();
}

fn parse_info(line: &str) -> Option<EngineInfo> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let depth = fields
        .windows(2)
        .find(|pair| pair[0] == "depth")
        .and_then(|pair| pair[1].parse().ok());
    let score_index = fields.iter().position(|field| *field == "score")?;
    let (cp, mate) = match (fields.get(score_index + 1)?, fields.get(score_index + 2)?) {
        (&"cp", value) => (value.parse().ok(), None),
        (&"mate", value) => (None, value.parse().ok()),
        _ => return None,
    };
    let pv = fields
        .iter()
        .position(|field| *field == "pv")
        .map(|index| {
            fields[index + 1..]
                .iter()
                .take(8)
                .map(|s| (*s).to_owned())
                .collect()
        })
        .unwrap_or_default();
    Some(EngineInfo {
        score_cp: cp,
        mate_in: mate,
        depth,
        principal_variation: pv,
    })
}

fn mate_score(mate: i32) -> i32 {
    if mate >= 0 {
        30_000 - mate.min(1000)
    } else {
        -30_000 - mate.max(-1000)
    }
}

fn classify_move(loss_cp: i32, sacrifice: bool) -> &'static str {
    if sacrifice && loss_cp <= 25 {
        "Brilliant"
    } else if loss_cp <= 10 {
        "Best"
    } else if loss_cp <= 35 {
        "Excellent"
    } else if loss_cp <= 80 {
        "Inaccuracy"
    } else if loss_cp <= 180 {
        "Mistake"
    } else {
        "Blunder"
    }
}

fn spawn_engine(path: &PathBuf) -> std::io::Result<Child> {
    let mut command = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn terminate(process: &mut Child) {
    let _ = process.kill();
    let _ = process.wait();
}

fn set_shared(shared: &Arc<Mutex<AnalysisSnapshot>>, status: String) {
    if let Ok(mut snapshot) = shared.lock() {
        snapshot.status = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_centipawn_loss_and_sacrifice() {
        assert_eq!(classify_move(5, false), "Best");
        assert_eq!(classify_move(55, false), "Inaccuracy");
        assert_eq!(classify_move(120, false), "Mistake");
        assert_eq!(classify_move(240, false), "Blunder");
        assert_eq!(classify_move(12, true), "Brilliant");
    }

    #[test]
    fn parses_uci_score_and_principal_variation() {
        let info = parse_info("info depth 14 score cp 32 nodes 1000 pv e2e4 e7e5 g1f3").unwrap();
        assert_eq!(info.score_cp, Some(32));
        assert_eq!(info.depth, Some(14));
        assert_eq!(info.principal_variation, ["e2e4", "e7e5", "g1f3"]);
    }
}
