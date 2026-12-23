//! Überträgt Dateien und Ordner über das SCP-Protokoll.
//!
//! Die Daten laufen durch die bereits angemeldete SSH-Verbindung eines Tabs
//! (Multiplexing über `ControlPath`), daher ist keine erneute Anmeldung nötig.
//! Auf dem Server wird nur `sh` und das übliche `scp` gebraucht.
//!
//! In beide Richtungen landet alles zuerst in einem versteckten Zwischenordner
//! am Ziel und wird erst übernommen, wenn es vollständig ist. Beim Hochladen
//! räumt ihn das Skript auf dem Server auf, auch wenn die Verbindung wegbricht.

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Trennt Ausgaben der Login-Shell (z. B. aus `.bashrc`) von unseren Daten.
const READY: &str = "ssh-manager-ready";
/// Meldet, dass eine Datei vollständig an ihrem Ziel liegt.
const STORED: &str = "ssh-manager-stored";
const EXIT_BAD_DIR: i32 = 3;
/// Übertragung gescheitert, Zwischenordner ist gelöscht.
const EXIT_CLEANED: i32 = 4;
/// So lange darf der Server nach einem Abbruch aufräumen.
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(10);

// Zielordner und Dateinamen kommen über die Standardeingabe statt über die
// Befehlszeile. So muss nichts für die (unbekannte) Login-Shell maskiert werden.
macro_rules! remote_script {
    ($prepare:literal, $action:literal) => {
        concat!(
            "sh -c 'IFS= read -r d; ",
            "case \"$d\" in \"\") d=.;; \"~\") d=$HOME;; \"~/\"*) d=$HOME/${d#??};; esac; ",
            "CDPATH= cd -- \"$d\" >/dev/null || exit 3; ",
            $prepare,
            "echo ssh-manager-ready; ",
            $action,
            "'"
        )
    };
}
// Je Eintrag: Art (f/d) und Name lesen, mit `scp` in den Zwischenordner
// empfangen, austauschen. `cp -p` übernimmt vorher Rechte und Besitzer einer
// vorhandenen Datei. Durch Symlinks wird hindurchgeschrieben, statt sie zu
// ersetzen. Vorhandene Ordner werden zusammengeführt.
const RECEIVE: &str = remote_script!(
    "t=./.ssh-manager-$$; mkdir -m 700 $t || exit 3; \
     trap \"rm -rf $t\" 0; trap \"exit 4\" 1 2 13 15; ",
    "while IFS= read -r k && IFS= read -r n; do \
     if [ $k = f ] && [ -d \"./$n\" ]; then \
     echo \"Am Ziel liegt ein Ordner mit diesem Namen.\" >&2; exit 4; fi; \
     if [ $k = d ] && [ -e \"./$n\" ] && [ ! -d \"./$n\" ]; then \
     echo \"Am Ziel liegt eine Datei mit diesem Namen.\" >&2; exit 4; fi; \
     if [ $k = f ] && [ -f \"./$n\" ]; then cp -p \"./$n\" $t/f || exit 4; fi; \
     scp -r -t $t/f || exit 4; \
     if [ $k = d ] && [ -d \"./$n\" ]; then cp -R $t/f/. \"./$n/\" && rm -rf $t/f; \
     elif [ -L \"./$n\" ]; then cat $t/f >\"./$n\" && rm -f $t/f; \
     else mv -f $t/f \"./$n\"; fi || exit 4; \
     echo ssh-manager-stored; done"
);
// Namen lesen bis zur Leerzeile, dann alles senden.
const SEND: &str = remote_script!(
    "",
    "set --; while IFS= read -r n && [ -n \"$n\" ]; do set -- \"$@\" \"./$n\"; done; \
     exec scp -r -f \"$@\""
);
// Erste Zeile: vollständiger Pfad. Danach Art und Name, mit NUL getrennt.
const LIST: &str = remote_script!(
    "[ -r . ] || { echo \"Keine Leserechte.\" >&2; exit 3; }; ",
    "pwd; for f in .* *; do \
     if [ \"$f\" = . ] || [ \"$f\" = .. ]; then continue; fi; \
     if [ -d \"./$f\" ]; then printf \"d%s\\0\" \"$f\"; \
     elif [ -f \"./$f\" ]; then printf \"f%s\\0\" \"$f\"; fi; done"
);
const LIST_EXISTING: &str = remote_script!(
    "",
    "while IFS= read -r n; do \
     if [ -e \"./$n\" ] || [ -L \"./$n\" ]; then printf \"%s\\n\" \"$n\"; fi; done"
);

/// Inhalt eines Ordners auf dem Server.
#[derive(Debug)]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    /// Anzahl ausgelassener Einträge mit nicht darstellbaren Namen.
    pub hidden: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
}

/// Eine angemeldete Verbindung, über die übertragen wird.
#[derive(Clone)]
pub struct Target {
    pub destination: String,
    /// Verbindungsdaten, falls sie nicht aus `~/.ssh/config` stammen.
    pub options: Vec<String>,
    pub control_path: PathBuf,
}

impl Target {
    fn command(&self, script: &str) -> Command {
        let mut command = Command::new("ssh");
        command
            .arg("-T")
            .arg("-o")
            .arg(control_path_option(&self.control_path))
            // BatchMode: Rückfragen könnte hier niemand beantworten. RemoteCommand
            // und Weiterleitungen aus der Konfiguration gelten nur fürs Terminal.
            .args(["-o", "ControlMaster=no", "-o", "BatchMode=yes"])
            .args(["-o", "RemoteCommand=none", "-o", "ClearAllForwardings=yes"])
            .args(&self.options)
            .args(["--", &self.destination, script]);
        command
    }

    /// Welche der Dateien gibt es im Zielordner schon?
    pub fn existing(&self, dir: &str, files: &[PathBuf], job: &Job) -> Result<Vec<String>, String> {
        existing(self.command(LIST_EXISTING), dir, files, job)
    }

    /// Listet einen Ordner auf, leer steht für das Home-Verzeichnis.
    pub fn list(&self, dir: &str, job: &Job) -> Result<Listing, String> {
        list(self.command(LIST), dir, job)
    }

    /// Lädt Einträge eines Ordners in einen lokalen Ordner herunter und
    /// überschreibt dabei vorhandene Dateien. Liefert, was angekommen ist.
    pub fn receive(
        &self,
        dir: &str,
        names: &[String],
        local_dir: &Path,
        job: &Arc<Job>,
    ) -> Result<Vec<String>, String> {
        let _active = Active::register(job);
        receive(self.command(SEND), dir, names, local_dir, job)
    }

    /// Lädt Dateien und Ordner in den Zielordner hoch, überschreibt vorhandene.
    pub fn send(&self, dir: &str, files: &[PathBuf], job: &Arc<Job>) -> Result<(), String> {
        let _active = Active::register(job);
        send(self.command(RECEIVE), dir, files, job)
    }
}

pub fn control_path_option(path: &Path) -> String {
    format!("ControlPath=\"{}\"", path.display())
}

/// Laufende Übertragungen, damit sie beim Beenden aufräumen können.
static ACTIVE: Mutex<Vec<Arc<Job>>> = Mutex::new(Vec::new());

struct Active(Arc<Job>);

impl Active {
    fn register(job: &Arc<Job>) -> Self {
        ACTIVE.lock().unwrap().push(job.clone());
        Active(job.clone())
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().retain(|job| !Arc::ptr_eq(job, &self.0));
    }
}

/// Bricht alle Übertragungen ab und wartet kurz, bis sie aufgeräumt haben.
pub fn shutdown() {
    for job in ACTIVE.lock().unwrap().iter() {
        job.cancel();
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ACTIVE.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

/// Fortschritt und Abbruch einer Übertragung, zwischen Threads geteilt.
#[derive(Default)]
pub struct Job {
    done: AtomicU64,
    /// Gesamtgröße, beim Herunterladen die Größe der aktuellen Datei.
    total: AtomicU64,
    /// Stand von `done` beim Beginn der aktuellen Datei (nur Herunterladen).
    offset: AtomicU64,
    skipped: Mutex<Vec<String>>,
    cancelled: AtomicBool,
    /// Ab hier liegt auf dem Server etwas, das bei Abbruch aufzuräumen ist.
    transferring: AtomicBool,
    current: Mutex<String>,
    child: Mutex<Option<Child>>,
}

impl Job {
    /// Insgesamt übertragene Bytes.
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    /// Anteil zwischen 0 und 1, siehe `total`.
    pub fn fraction(&self) -> f64 {
        let done = self.done().saturating_sub(self.offset.load(Ordering::Relaxed));
        (done as f64 / self.total.load(Ordering::Relaxed).max(1) as f64).min(1.0)
    }

    /// Einträge, die nicht übertragen werden konnten.
    pub fn skipped(&self) -> Vec<String> {
        self.skipped.lock().unwrap().clone()
    }

    fn skip(&self, text: impl Into<String>) {
        self.skipped.lock().unwrap().push(text.into());
    }

    fn set_current(&self, name: &str) {
        *self.current.lock().unwrap() = name.to_string();
    }

    /// Name der Datei, die gerade übertragen wird.
    pub fn current(&self) -> String {
        self.current.lock().unwrap().clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Bricht ab. Eine laufende Übertragung endet geordnet, damit der Server
    /// seinen Zwischenordner löschen kann. Reagiert er nicht, wird sie beendet.
    pub fn cancel(self: &Arc<Self>) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.transferring.load(Ordering::SeqCst) {
            let job = self.clone();
            thread::spawn(move || {
                thread::sleep(CLEANUP_TIMEOUT);
                job.kill();
            });
        } else {
            self.kill();
        }
    }

    fn kill(&self) {
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if self.is_cancelled() {
            return Err(io::Error::other("Abgebrochen."));
        }
        Ok(())
    }

    fn start(&self, mut command: Command) -> io::Result<Remote> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin ist umgeleitet");
        let stdout = child.stdout.take().expect("stdout ist umgeleitet");
        let mut stderr = child.stderr.take().expect("stderr ist umgeleitet");
        *self.child.lock().unwrap() = Some(child);
        if self.is_cancelled() {
            self.kill(); // Abbruch kam vor dem Start an
        }
        Ok(Remote {
            stdin,
            stdout: BufReader::new(stdout),
            stderr: thread::spawn(move || {
                let mut text = Vec::new();
                let _ = stderr.read_to_end(&mut text);
                String::from_utf8_lossy(&text).trim().to_string()
            }),
        })
    }

    fn wait(&self) -> Option<ExitStatus> {
        loop {
            // Nicht mit gehaltener Sperre warten, sonst blockiert `cancel`.
            match self.child.lock().unwrap().as_mut()?.try_wait() {
                Ok(None) => {}
                Ok(status) => return status,
                Err(_) => return None,
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

struct Remote {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: JoinHandle<String>,
}

impl Remote {
    /// Übergibt den Zielordner und wartet, bis der Server ihn geöffnet hat.
    fn open_dir(&mut self, dir: &str) -> io::Result<()> {
        writeln!(self.stdin, "{dir}")?;
        self.expect_line(READY)
    }

    /// Überspringt Ausgaben bis zur angegebenen Zeile.
    fn expect_line(&mut self, expected: &str) -> io::Result<()> {
        let mut line = Vec::new();
        loop {
            line.clear();
            if self.stdout.read_until(b'\n', &mut line)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if line.trim_ascii_end().ends_with(expected.as_bytes()) {
                return Ok(());
            }
        }
    }

    /// Liest eine SCP-Bestätigung: 0 = in Ordnung, 1 und 2 = Fehlertext folgt.
    fn acknowledge(&mut self) -> io::Result<()> {
        let mut code = [0];
        self.stdout.read_exact(&mut code)?;
        if code[0] == 0 {
            return Ok(());
        }
        let mut message = Vec::new();
        self.stdout.read_until(b'\n', &mut message)?;
        Err(io::Error::other(
            String::from_utf8_lossy(&message).trim().to_string(),
        ))
    }

    /// Beendet die Verbindung und wählt die aussagekräftigste Fehlermeldung.
    fn finish(self, job: &Job, result: io::Result<()>) -> Result<(), String> {
        self.finish_with(job, result, &[0])
    }

    fn finish_with(
        self,
        job: &Job,
        result: io::Result<()>,
        success: &[i32],
    ) -> Result<(), String> {
        drop(self.stdin);
        drop(self.stdout);
        let status = job.wait();
        let stderr = self.stderr.join().unwrap_or_default();
        let code = status.and_then(|s| s.code());
        if result.is_ok() && code.is_some_and(|c| success.contains(&c)) {
            return Ok(());
        }
        // Endet das Skript selbst, hat es den Zwischenordner gelöscht.
        let cleaned = matches!(code, Some(0 | EXIT_BAD_DIR | EXIT_CLEANED));
        let transferring = job.transferring.load(Ordering::SeqCst);
        let leftover = if transferring && !cleaned {
            "\nOb der Server aufgeräumt hat, ließ sich nicht bestätigen. Im Zielordner \
             kann ein versteckter Ordner „.ssh-manager-…“ zurückgeblieben sein."
        } else {
            ""
        };
        if job.is_cancelled() {
            let done = if transferring && cleaned {
                " Unvollständiges wurde vom Server gelöscht."
            } else {
                ""
            };
            return Err(format!("Abgebrochen.{done}{leftover}"));
        }
        if code == Some(EXIT_BAD_DIR) {
            return Err(format!("Ordner nicht zugänglich: {stderr}"));
        }
        let message = match result {
            // Andere Arten sind nur Folgen des Verbindungsendes („broken pipe“).
            Err(e) if e.kind() == io::ErrorKind::Other => e.to_string(),
            _ if stderr.is_empty() => "Die Verbindung wurde unerwartet beendet.".into(),
            _ => stderr,
        };
        Err(message + leftover)
    }
}

fn file_name(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.contains(char::is_control))
        .ok_or_else(|| format!("Dateiname nicht unterstützt: {}", path.display()))
}

fn check_dir(dir: &str) -> Result<(), String> {
    if dir.contains(char::is_control) {
        return Err("Der Zielordner enthält nicht erlaubte Zeichen.".into());
    }
    Ok(())
}

fn existing(command: Command, dir: &str, files: &[PathBuf], job: &Job) -> Result<Vec<String>, String> {
    check_dir(dir)?;
    let names = files.iter().map(|f| file_name(f)).collect::<Result<Vec<_>, _>>()?;
    let mut remote = job.start(command).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    let result = (|| {
        remote.open_dir(dir)?;
        // Je Name höchstens eine Zeile Antwort, deshalb abwechselnd mit einem
        // eigenen Thread schreiben: Volle Puffer könnten sonst beide blockieren.
        thread::scope(|scope| {
            let mut stdin = &remote.stdin;
            let names = &names;
            let writer = scope.spawn(move || {
                // Leere Zeile: `./` existiert immer und markiert das Ende.
                names.iter().try_for_each(|n| writeln!(stdin, "{n}"))?;
                writeln!(stdin)
            });
            for line in remote.stdout.by_ref().lines() {
                match line? {
                    end if end.is_empty() => break,
                    name => found.push(name),
                }
            }
            writer.join().expect("Schreib-Thread läuft durch")
        })
    })();
    remote.finish(job, result)?;
    Ok(found)
}

fn send(command: Command, dir: &str, files: &[PathBuf], job: &Job) -> Result<(), String> {
    check_dir(dir)?;
    let total = files.iter().map(|f| size_of(f)).sum();
    job.total.store(total, Ordering::Relaxed);
    let mut remote = job.start(command).map_err(|e| e.to_string())?;
    let mut stored: Vec<&str> = Vec::new();
    let result = (|| {
        remote.open_dir(dir)?;
        job.transferring.store(true, Ordering::SeqCst);
        for path in files {
            job.check_cancelled()?;
            let name = file_name(path).map_err(io::Error::other)?;
            let is_dir = path.is_dir();
            writeln!(remote.stdin, "{}\n{name}", if is_dir { "d" } else { "f" })?;
            remote.acknowledge()?; // `scp` ist bereit
            if is_dir {
                send_dir(&mut remote, path, name, name, job)?;
            } else {
                send_file(&mut remote, path, name, name, job)?;
            }
            // `E` beendet `scp`, danach übernimmt das Skript den Eintrag.
            remote.stdin.write_all(b"E\n")?;
            remote.acknowledge()?;
            remote.expect_line(STORED)?;
            stored.push(name);
        }
        Ok(())
    })();
    remote.finish(job, result).map_err(|message| {
        let mut text = match files.get(stored.len()).map(|f| file_name(f)) {
            Some(Ok(name)) if job.transferring.load(Ordering::SeqCst) => {
                format!("„{name}“: {message}")
            }
            _ => message,
        };
        if !stored.is_empty() {
            text += &format!("\nBereits vollständig hochgeladen: {}", stored.join(", "));
        }
        text
    })
}

/// Was beim rekursiven Hochladen mitkommt. Verlinkte Ordner nicht, sie könnten
/// im Kreis führen, ebenso wenig Sockets und andere Sonderdateien.
fn is_sendable(path: &Path) -> bool {
    path.is_file() || (path.is_dir() && !path.is_symlink())
}

fn size_of(path: &Path) -> u64 {
    if !path.is_dir() {
        return fs::metadata(path).map_or(0, |m| m.len());
    }
    let entries = fs::read_dir(path).into_iter().flatten().flatten();
    entries
        .map(|e| e.path())
        .filter(|p| is_sendable(p))
        .map(|p| size_of(&p))
        .sum()
}

/// `shown` ist der Pfad für Anzeige und Meldungen.
fn send_dir(
    remote: &mut Remote,
    path: &Path,
    name: &str,
    shown: &str,
    job: &Job,
) -> io::Result<()> {
    let local = |e: io::Error| io::Error::other(format!("„{shown}“ nicht lesbar: {e}"));
    // Eigene Rechte immer setzen, sonst ließe sich der Ordner nicht füllen.
    let mode = fs::metadata(path).map_err(local)?.permissions().mode() & 0o777 | 0o700;
    let mut entries = fs::read_dir(path)
        .and_then(|entries| entries.map(|e| Ok(e?.path())).collect::<io::Result<Vec<_>>>())
        .map_err(local)?;
    entries.sort();
    writeln!(remote.stdin, "D{mode:04o} 0 {name}")?;
    remote.acknowledge()?;
    for entry in entries {
        job.check_cancelled()?;
        match file_name(&entry) {
            Ok(name) if is_sendable(&entry) => {
                let shown = format!("{shown}/{name}");
                if entry.is_dir() {
                    send_dir(remote, &entry, name, &shown, job)?;
                } else {
                    send_file(remote, &entry, name, &shown, job)?;
                }
            }
            _ => job.skip(entry.display().to_string()),
        }
    }
    writeln!(remote.stdin, "E")?;
    remote.acknowledge()
}

fn send_file(
    remote: &mut Remote,
    path: &Path,
    name: &str,
    shown: &str,
    job: &Job,
) -> io::Result<()> {
    // Lokale Fehler als `Other` melden, damit ihr Text angezeigt wird.
    let local = |e: io::Error| io::Error::other(format!("„{shown}“ nicht lesbar: {e}"));
    job.set_current(shown);
    let mut file = File::open(path).map_err(local)?;
    let metadata = file.metadata().map_err(local)?;
    if !metadata.is_file() {
        return Err(io::Error::other("Nur Dateien und Ordner sind möglich."));
    }
    let mode = metadata.permissions().mode() & 0o777;
    writeln!(remote.stdin, "C{mode:04o} {} {name}", metadata.len())?;
    remote.acknowledge()?;

    let mut remaining = metadata.len();
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        job.check_cancelled()?;
        let limit = buffer.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let count = file.read(&mut buffer[..limit]).map_err(local)?;
        if count == 0 {
            return Err(io::Error::other(format!("„{shown}“ wurde währenddessen gekürzt.")));
        }
        remote.stdin.write_all(&buffer[..count])?;
        remaining -= count as u64;
        job.done.fetch_add(count as u64, Ordering::Relaxed);
    }
    remote.stdin.write_all(&[0])?;
    remote.acknowledge()
}

fn list(command: Command, dir: &str, job: &Job) -> Result<Listing, String> {
    check_dir(dir)?;
    let mut remote = job.start(command).map_err(|e| e.to_string())?;
    let mut path = Vec::new();
    let mut raw = Vec::new();
    let result = (|| {
        remote.open_dir(dir)?;
        remote.stdout.read_until(b'\n', &mut path)?;
        remote.stdout.read_to_end(&mut raw)?;
        Ok(())
    })();
    remote.finish(job, result)?;

    let mut listing = Listing {
        path: String::from_utf8_lossy(path.trim_ascii_end()).into_owned(),
        entries: Vec::new(),
        hidden: 0,
    };
    for item in raw.split(|b| *b == 0).filter(|item| item.len() > 1) {
        match std::str::from_utf8(&item[1..]) {
            Ok(name) if is_plain_name(name) => listing.entries.push(Entry {
                name: name.to_string(),
                is_dir: item[0] == b'd',
            }),
            _ => listing.hidden += 1,
        }
    }
    listing
        .entries
        .sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase(), e.name.clone()));
    Ok(listing)
}

/// Ein einzelner Name, der nicht aus dem Zielordner hinausführt.
fn is_plain_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(|c: char| c == '/' || c.is_control())
}

/// Welche Namen gibt es im lokalen Ordner schon?
pub fn local_existing(dir: &Path, names: &[String]) -> Vec<String> {
    let exists = |name: &&String| dir.join(name).symlink_metadata().is_ok();
    names.iter().filter(exists).cloned().collect()
}

/// Lokaler Zwischenordner, der sich selbst wieder löscht.
struct TempDir(PathBuf);

impl TempDir {
    fn new(parent: &Path) -> io::Result<Self> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let number = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".ssh-manager-{}-{number}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(TempDir(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn save_error(e: io::Error) -> io::Error {
    io::Error::other(format!("Lokales Speichern fehlgeschlagen: {e}"))
}

fn receive(
    command: Command,
    dir: &str,
    names: &[String],
    local_dir: &Path,
    job: &Job,
) -> Result<Vec<String>, String> {
    check_dir(dir)?;
    if !names.iter().all(|name| is_plain_name(name)) {
        return Err("Dateiname nicht unterstützt.".into());
    }
    let temp = TempDir::new(local_dir).map_err(|e| save_error(e).to_string())?;
    let mut remote = job.start(command).map_err(|e| e.to_string())?;
    let mut stored = Vec::new();
    let result = (|| {
        remote.open_dir(dir)?;
        for name in names {
            writeln!(remote.stdin, "{name}")?;
        }
        remote.stdin.write_all(b"\n\0")?; // Ende der Liste, dann „bereit“
        receive_entries(&mut remote, &temp.0, names, local_dir, &mut stored, job)
    })();
    // `scp` endet mit 1, wenn es einzelne Dateien nicht lesen konnte.
    let success: &[i32] = if job.skipped().is_empty() { &[0] } else { &[0, 1] };
    match remote.finish_with(job, result, success) {
        Ok(()) => Ok(stored),
        Err(text) if stored.is_empty() => Err(text),
        Err(text) => Err(format!(
            "{text}\nBereits vollständig heruntergeladen: {}",
            stored.join(", ")
        )),
    }
}

/// Verarbeitet den Datenstrom von `scp -f`. Der Server gilt dabei als nicht
/// vertrauenswürdig: Er darf nur Angefordertes innerhalb von `temp` anlegen.
fn receive_entries(
    remote: &mut Remote,
    temp: &Path,
    names: &[String],
    local_dir: &Path,
    stored: &mut Vec<String>,
    job: &Job,
) -> io::Result<()> {
    let unexpected = || io::Error::other("Unerwartete Antwort des Servers.");
    // Offene Ordner, relativ zu `temp`.
    let mut open: Vec<String> = Vec::new();
    loop {
        let mut line = Vec::new();
        if remote.stdout.read_until(b'\n', &mut line)? == 0 {
            // Mitten in einem Ordner ist das Ende ein Verbindungsabbruch.
            return if open.is_empty() {
                Ok(())
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let text = String::from_utf8_lossy(&line[1..]).trim_end_matches('\n').to_string();
        match line[0] {
            1 => {
                job.skip(text.trim_start_matches("scp: "));
                continue; // Warnungen werden nicht bestätigt
            }
            2 => return Err(io::Error::other(text)),
            b'T' => {}
            b'E' => {
                let name = open.pop().ok_or_else(unexpected)?;
                if open.is_empty() {
                    place(&temp.join(&name), &local_dir.join(&name)).map_err(save_error)?;
                    stored.push(name);
                }
            }
            kind @ (b'C' | b'D') => {
                let mut parts = text.splitn(3, ' ');
                let mode = parts.next().and_then(|m| u32::from_str_radix(m, 8).ok());
                let size = parts.next().and_then(|s| s.parse::<u64>().ok());
                let (Some(mode), Some(size), Some(name)) = (mode, size, parts.next()) else {
                    return Err(unexpected());
                };
                let requested = !open.is_empty()
                    || (names.iter().any(|n| n == name) && !stored.iter().any(|n| n == name));
                if !is_plain_name(name) || !requested {
                    return Err(unexpected());
                }
                let relative = match open.last() {
                    Some(parent) => format!("{parent}/{name}"),
                    None => name.to_string(),
                };
                let path = temp.join(&relative);
                if kind == b'D' {
                    DirBuilder::new()
                        .mode(mode & 0o777 | 0o700)
                        .create(&path)
                        .map_err(save_error)?;
                    open.push(relative);
                } else {
                    job.set_current(&relative);
                    job.offset.store(job.done(), Ordering::Relaxed);
                    job.total.store(size, Ordering::Relaxed);
                    remote.stdin.write_all(&[0])?;
                    receive_file(remote, &path, mode & 0o777, size, job)?;
                    match remote.acknowledge() {
                        Ok(()) => {
                            if open.is_empty() {
                                place(&path, &local_dir.join(name)).map_err(save_error)?;
                                stored.push(name.to_string());
                            }
                        }
                        // Lesefehler auf dem Server: Der Inhalt ist unbrauchbar.
                        Err(e) if e.kind() == io::ErrorKind::Other => {
                            fs::remove_file(&path).map_err(save_error)?;
                            job.skip(format!("{relative}: {e}"));
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            _ => return Err(unexpected()),
        }
        remote.stdin.write_all(&[0])?;
    }
}

fn receive_file(
    remote: &mut Remote,
    path: &Path,
    mode: u32,
    size: u64,
    job: &Job,
) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(save_error)?;
    let mut remaining = size;
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        let limit = buffer.len().min(usize::try_from(remaining).unwrap_or(usize::MAX));
        let count = remote.stdout.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        file.write_all(&buffer[..count]).map_err(save_error)?;
        remaining -= count as u64;
        job.done.fetch_add(count as u64, Ordering::Relaxed);
    }
    Ok(())
}

/// Verschiebt Fertiges ans Ziel. Vorhandene Ordner werden zusammengeführt,
/// vorhandene Dateien ersetzt, ihre Rechte bleiben erhalten.
fn place(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        if !to.is_dir() {
            if to.symlink_metadata().is_ok() {
                return Err(io::Error::other(format!("„{}“ ist kein Ordner", to.display())));
            }
            return fs::rename(from, to);
        }
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            place(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if to.is_dir() {
        return Err(io::Error::other(format!("„{}“ ist ein Ordner", to.display())));
    }
    if to.is_symlink() {
        return fs::copy(from, to).map(drop); // durch den Link hindurch
    }
    if let Ok(metadata) = fs::metadata(to) {
        fs::set_permissions(from, metadata.permissions())?;
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Führt das Server-Skript lokal aus, ohne SSH. Benötigt `scp`.
    fn local(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.arg("-c").arg(format!("echo Willkommen; {script}"));
        command
    }

    struct Dirs(PathBuf);
    impl Dirs {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("ssh-manager-{name}-{}", std::process::id()));
            fs::create_dir_all(root.join("ziel ordner's")).unwrap();
            Dirs(root)
        }
        fn target(&self) -> PathBuf {
            self.0.join("ziel ordner's")
        }
        fn file(&self, name: &str, content: &[u8]) -> PathBuf {
            fs::write(self.0.join(name), content).unwrap();
            self.0.join(name)
        }
    }
    impl Drop for Dirs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn cancelling_keeps_the_old_file_and_cleans_up() {
        let dirs = Dirs::new("cancel");
        let target = dirs.target();
        fs::write(target.join("gross"), "alt").unwrap();
        let small = dirs.file("klein", b"fertig");
        let big = dirs.file("gross", b"");
        File::options().write(true).open(&big).unwrap().set_len(4 << 30).unwrap();

        let job = Arc::new(Job::default());
        let (other, dir) = (job.clone(), target.to_str().unwrap().to_string());
        let thread = thread::spawn(move || send(local(RECEIVE), &dir, &[small, big], &other));
        while job.done() < 1_000_000 && !thread.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        let message = thread.join().unwrap().unwrap_err();
        assert!(message.contains("wurde vom Server gelöscht"), "{message}");
        assert!(message.contains("hochgeladen: klein"), "{message}");
        assert_eq!(names(&target), ["gross", "klein"]);
        assert_eq!(fs::read(target.join("gross")).unwrap(), b"alt");
    }

    #[test]
    fn overwriting_keeps_permissions_and_symlinks() {
        let dirs = Dirs::new("overwrite");
        let target = dirs.target();
        fs::write(target.join("a"), "alter, laengerer Inhalt").unwrap();
        fs::set_permissions(target.join("a"), fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(target.join("echt"), "alt").unwrap();
        std::os::unix::fs::symlink("echt", target.join("b")).unwrap();
        let files = [dirs.file("a", b"neu"), dirs.file("b", b"neu")];
        send(local(RECEIVE), target.to_str().unwrap(), &files, &Job::default()).unwrap();
        assert_eq!(fs::read(target.join("a")).unwrap(), b"neu");
        let mode = fs::metadata(target.join("a")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(target.join("b").is_symlink());
        assert_eq!(fs::read(target.join("echt")).unwrap(), b"neu");
        assert_eq!(names(&target), ["a", "b", "echt"]);
    }

    #[test]
    fn sends_files_and_finds_existing() {
        let dirs = Dirs::new("send");
        let big: Vec<u8> = (0..300_000u32).map(|i| i as u8).collect();
        let files = [
            dirs.file("a 'b' $(c) \\ü.txt", b"hallo"),
            dirs.file("-leer", b""),
            dirs.file("gross", &big),
        ];
        fs::set_permissions(&files[0], fs::Permissions::from_mode(0o750)).unwrap();
        let target = dirs.target();
        let dir = target.to_str().unwrap();

        let list = || existing(local(LIST_EXISTING), dir, &files, &Job::default()).unwrap();
        assert!(list().is_empty());
        let job = Job::default();
        send(local(RECEIVE), dir, &files, &job).unwrap();
        assert_eq!(job.done(), 300_005);
        assert_eq!(list(), ["a 'b' $(c) \\ü.txt", "-leer", "gross"]);
        for file in &files {
            let copy = target.join(file.file_name().unwrap());
            assert_eq!(fs::read(file).unwrap(), fs::read(copy).unwrap());
        }
        let copy = fs::metadata(target.join("a 'b' $(c) \\ü.txt")).unwrap();
        assert_eq!(copy.permissions().mode() & 0o700, 0o700);
    }

    #[test]
    fn reports_errors() {
        let dirs = Dirs::new("errors");
        let file = [dirs.file("x", b"neu")];
        let target = dirs.target();
        let missing = send(local(RECEIVE), "/gibt/es/nicht", &file, &Job::default()).unwrap_err();
        assert!(missing.starts_with("Ordner nicht zugänglich"), "{missing}");
        // Ein Ordner mit demselben Namen darf nicht ersetzt werden.
        fs::create_dir(target.join("x")).unwrap();
        let clash = send(local(RECEIVE), target.to_str().unwrap(), &file, &Job::default());
        let clash = clash.unwrap_err();
        assert!(clash.starts_with("„x“: Am Ziel liegt ein Ordner"), "{clash}");
        assert_eq!(names(&target), ["x"]);
        assert!(send(local(RECEIVE), "a\nb", &file, &Job::default()).is_err());
    }

    #[test]
    fn can_be_cancelled() {
        let job = Arc::new(Job::default());
        let other = job.clone();
        let thread = thread::spawn(move || send(Command::new("cat"), "", &[], &other));
        // `cat` antwortet nie mit der Bereit-Zeile, ohne Abbruch hinge es ewig.
        thread::sleep(Duration::from_millis(100));
        job.cancel();
        assert_eq!(thread.join().unwrap(), Err("Abgebrochen.".into()));
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("unter/leer")).unwrap();
        fs::write(root.join("a b.txt"), "eins").unwrap();
        fs::write(root.join("unter/.versteckt"), "zwei").unwrap();
    }

    #[test]
    fn sends_folders_and_merges() {
        let dirs = Dirs::new("send-dir");
        let target = dirs.target();
        let source = dirs.0.join("mein ordner");
        tree(&source);
        std::os::unix::fs::symlink(".", source.join("kreis")).unwrap();
        let send_it = || {
            let job = Job::default();
            send(local(RECEIVE), target.to_str().unwrap(), std::slice::from_ref(&source), &job).unwrap();
            assert_eq!(job.skipped().len(), 1);
            assert_eq!(job.done(), 8);
            assert_eq!(job.fraction(), 1.0);
        };
        send_it();
        let copy = target.join("mein ordner");
        assert_eq!(names(&copy), ["a b.txt", "unter"]);
        assert_eq!(names(&copy.join("unter")), [".versteckt", "leer"]);
        // Zweiter Lauf: ersetzt Gleichnamiges, lässt Fremdes stehen.
        fs::write(copy.join("a b.txt"), "alter Inhalt").unwrap();
        fs::write(copy.join("fremd"), "bleibt").unwrap();
        send_it();
        assert_eq!(names(&copy), ["a b.txt", "fremd", "unter"]);
        assert_eq!(fs::read(copy.join("a b.txt")).unwrap(), b"eins");
        assert_eq!(names(&target), ["mein ordner"]);
        // Ordner auf vorhandene Datei: abgelehnt.
        fs::remove_dir_all(&copy).unwrap();
        fs::write(&copy, "datei").unwrap();
        let result = send(local(RECEIVE), target.to_str().unwrap(), &[source], &Job::default());
        assert!(result.unwrap_err().contains("liegt eine Datei"));
        assert_eq!(fs::read(&copy).unwrap(), b"datei");
    }

    #[test]
    fn lists_folders() {
        let dirs = Dirs::new("list");
        let target = dirs.target();
        tree(&target);
        fs::write(target.join("zeile\numbruch"), "").unwrap();
        fs::write(target.join("-x"), "").unwrap();
        let listing = list(local(LIST), target.to_str().unwrap(), &Job::default()).unwrap();
        assert_eq!(listing.path, target.to_str().unwrap());
        let shown: Vec<_> = listing.entries.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
        assert_eq!(shown, [("unter", true), ("-x", false), ("a b.txt", false)]);
        assert_eq!(listing.hidden, 1);
        let empty = list(local(LIST), target.join("unter/leer").to_str().unwrap(), &Job::default());
        assert!(empty.unwrap().entries.is_empty());
        assert!(list(local(LIST), "/gibt/es/nicht", &Job::default()).is_err());
    }

    #[test]
    fn receives_files_and_folders() {
        let dirs = Dirs::new("receive");
        let target = dirs.target();
        tree(&dirs.0.join("ordner"));
        let big: Vec<u8> = (0..300_000u32).map(|i| (i / 7) as u8).collect();
        dirs.file("gross 'ü' $x", &big);
        let wanted = ["ordner".to_string(), "gross 'ü' $x".to_string()];
        fs::create_dir(target.join("ordner")).unwrap();
        fs::write(target.join("ordner/a b.txt"), "alter Inhalt").unwrap();
        fs::write(target.join("ordner/fremd"), "bleibt").unwrap();
        assert_eq!(local_existing(&target, &wanted), ["ordner"]);

        let job = Job::default();
        let root = dirs.0.to_str().unwrap();
        receive(local(SEND), root, &wanted, &target, &job).unwrap();
        assert!(job.skipped().is_empty());
        assert_eq!(names(&target), ["gross 'ü' $x", "ordner"]);
        assert_eq!(fs::read(target.join("gross 'ü' $x")).unwrap(), big);
        assert_eq!(names(&target.join("ordner")), ["a b.txt", "fremd", "unter"]);
        assert_eq!(fs::read(target.join("ordner/a b.txt")).unwrap(), b"eins");
        assert_eq!(names(&target.join("ordner/unter")), [".versteckt", "leer"]);

        // Fehlendes wird übersprungen und gemeldet, der Rest kommt an.
        let job = Job::default();
        let wanted = ["fehlt".to_string(), "ordner".to_string()];
        let stored = receive(local(SEND), root, &wanted, &target, &job).unwrap();
        assert_eq!(stored, ["ordner"]);
        assert_eq!(job.skipped().len(), 1);
    }

    #[test]
    fn cancelled_download_leaves_nothing_behind() {
        let dirs = Dirs::new("receive-cancel");
        let target = dirs.target();
        let big = dirs.file("gross", b"");
        File::options().write(true).open(big).unwrap().set_len(4 << 30).unwrap();
        fs::write(target.join("gross"), "alt").unwrap();
        let job = Arc::new(Job::default());
        let (other, root, dest) = (job.clone(), dirs.0.clone(), target.clone());
        let thread = thread::spawn(move || {
            receive(local(SEND), root.to_str().unwrap(), &["gross".into()], &dest, &other)
        });
        while job.done() < 1_000_000 && !thread.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }
        job.cancel();
        assert_eq!(thread.join().unwrap(), Err("Abgebrochen.".into()));
        assert_eq!(names(&target), ["gross"]);
        assert_eq!(fs::read(target.join("gross")).unwrap(), b"alt");
    }

    #[test]
    fn rejects_malicious_servers() {
        let dirs = Dirs::new("evil");
        let target = dirs.target();
        for stream in [
            "C0644 3 ../boese\\nabc\\0",
            "C0644 3 anders\\nabc\\0",
            "D0755 0 ..\\n",
            "D0755 0 ok\\nC0644 3 ../../boese\\nabc\\0E\\n",
            "E\\n",
            "D0755 0 ok\\n", // endet mitten im Ordner
            "C0644 9 ok\\nabc",
        ] {
            let mut command = Command::new("sh");
            command.arg("-c").arg(format!("echo {READY}; printf '{stream}'; cat >/dev/null &"));
            let result = receive(command, "", &["ok".into()], &target, &Job::default());
            assert!(result.is_err(), "{stream}");
            assert!(names(&target).is_empty(), "{stream}");
            assert_eq!(names(&dirs.0), ["ziel ordner's"], "{stream}");
        }
    }
}
