//! Lädt Dateien über das SCP-Protokoll hoch.
//!
//! Die Daten laufen durch die bereits angemeldete SSH-Verbindung eines Tabs
//! (Multiplexing über `ControlPath`), daher ist keine erneute Anmeldung nötig.
//! Auf dem Server wird nur `sh` und das übliche `scp` gebraucht.
//!
//! Jede Datei landet zuerst in einem versteckten Zwischenordner im Zielordner
//! und ersetzt das Ziel erst, wenn sie vollständig ist. Bei einem Abbruch räumt
//! das Skript auf dem Server auf, auch wenn die Verbindung wegbricht.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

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
// Je Datei: Name lesen, mit `scp` in den Zwischenordner empfangen, austauschen.
// `cp -p` übernimmt vorher Rechte und Besitzer einer vorhandenen Datei. Durch
// Symlinks wird hindurchgeschrieben, statt sie zu ersetzen.
const RECEIVE: &str = remote_script!(
    "t=./.ssh-manager-$$; mkdir -m 700 $t || exit 3; \
     trap \"rm -rf $t\" 0; trap \"exit 4\" 1 2 13 15; ",
    "while IFS= read -r n; do \
     if [ -d \"./$n\" ]; then echo \"Am Ziel liegt ein Ordner mit diesem Namen.\" >&2; exit 4; fi; \
     if [ -f \"./$n\" ]; then cp -p \"./$n\" $t/f || exit 4; fi; \
     scp -t $t/f || exit 4; \
     if [ -L \"./$n\" ]; then cat $t/f >\"./$n\" && rm -f $t/f; \
     else mv -f $t/f \"./$n\"; fi || exit 4; \
     echo ssh-manager-stored; done"
);
const LIST_EXISTING: &str = remote_script!(
    "",
    "while IFS= read -r n; do \
     if [ -e \"./$n\" ] || [ -L \"./$n\" ]; then printf \"%s\\n\" \"$n\"; fi; done"
);

/// Eine angemeldete Verbindung, über die hochgeladen wird.
#[derive(Clone)]
pub struct Target {
    pub alias: String,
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
            .args(["--", &self.alias, script]);
        command
    }

    /// Welche der Dateien gibt es im Zielordner schon?
    pub fn existing(&self, dir: &str, files: &[PathBuf], job: &Job) -> Result<Vec<String>, String> {
        existing(self.command(LIST_EXISTING), dir, files, job)
    }

    /// Lädt die Dateien in den Zielordner hoch und überschreibt vorhandene.
    pub fn send(&self, dir: &str, files: &[PathBuf], job: &Job) -> Result<(), String> {
        send(self.command(RECEIVE), dir, files, job)
    }
}

pub fn control_path_option(path: &Path) -> String {
    format!("ControlPath=\"{}\"", path.display())
}

/// Fortschritt und Abbruch eines Uploads, zwischen Threads geteilt.
#[derive(Default)]
pub struct Job {
    sent: AtomicU64,
    cancelled: AtomicBool,
    /// Ab hier liegt auf dem Server etwas, das bei Abbruch aufzuräumen ist.
    transferring: AtomicBool,
    current: Mutex<String>,
    child: Mutex<Option<Child>>,
}

impl Job {
    pub fn sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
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
        drop(self.stdin);
        drop(self.stdout);
        let status = job.wait();
        let stderr = self.stderr.join().unwrap_or_default();
        let code = status.and_then(|s| s.code());
        if result.is_ok() && code == Some(0) {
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
                " Die unvollständige Datei wurde vom Server gelöscht."
            } else {
                ""
            };
            return Err(format!("Abgebrochen.{done}{leftover}"));
        }
        if code == Some(EXIT_BAD_DIR) {
            return Err(format!("Zielordner nicht zugänglich: {stderr}"));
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
    let mut remote = job.start(command).map_err(|e| e.to_string())?;
    let mut stored: Vec<&str> = Vec::new();
    let result = (|| {
        remote.open_dir(dir)?;
        job.transferring.store(true, Ordering::SeqCst);
        for path in files {
            job.check_cancelled()?;
            let name = file_name(path).map_err(io::Error::other)?;
            *job.current.lock().unwrap() = name.to_string();
            send_file(&mut remote, path, name, job)?;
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

fn send_file(remote: &mut Remote, path: &Path, name: &str, job: &Job) -> io::Result<()> {
    // Lokale Fehler als `Other` melden, damit ihr Text angezeigt wird.
    let local = |e: io::Error| io::Error::other(format!("Datei nicht lesbar: {e}"));
    let mut file = File::open(path).map_err(local)?;
    let metadata = file.metadata().map_err(local)?;
    if !metadata.is_file() {
        return Err(io::Error::other("Nur Dateien können hochgeladen werden."));
    }
    writeln!(remote.stdin, "{name}")?;
    remote.acknowledge()?; // `scp` ist bereit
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
            return Err(io::Error::other("Die Datei wurde währenddessen gekürzt."));
        }
        remote.stdin.write_all(&buffer[..count])?;
        remaining -= count as u64;
        job.sent.fetch_add(count as u64, Ordering::Relaxed);
    }
    remote.stdin.write_all(&[0])?;
    remote.acknowledge()?;
    // `E` beendet `scp`, danach tauscht das Skript die Datei aus.
    remote.stdin.write_all(b"E\n")?;
    remote.acknowledge()?;
    remote.expect_line(STORED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
        while job.sent() < 1_000_000 && !thread.is_finished() {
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
        assert_eq!(job.sent(), 300_005);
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
        assert!(missing.starts_with("Zielordner nicht zugänglich"), "{missing}");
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
}
