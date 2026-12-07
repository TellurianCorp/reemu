//! FFmpeg do alimentador: confere os codecs, monta a linha de comando e cuida do processo.
//!
//! O FFmpeg lê a imagem pelo `stdin`, o som por uma porta TCP local e devolve RTP em
//! portas locais. A linha de comando só tem portas locais, sem segredo nenhum.

use crate::{FeedError, FeedParams};
use log::{debug, warn};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};

/// Flag do Windows que impede o FFmpeg de abrir uma janela de console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Quais dos dois codecs necessários o FFmpeg tem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodecCheck {
    /// O FFmpeg tem o `libx264`.
    pub libx264: bool,
    /// O FFmpeg tem o `libopus`.
    pub libopus: bool,
}

impl CodecCheck {
    /// Os dois codecs estão presentes.
    pub fn ok(self) -> bool {
        self.libx264 && self.libopus
    }
}

/// Lê a saída de `ffmpeg -encoders`: conta só a linha cujo segundo campo é exatamente o nome do codec.
pub fn parse_encoders(listing: &str) -> CodecCheck {
    let mut check = CodecCheck {
        libx264: false,
        libopus: false,
    };
    for line in listing.lines() {
        match line.split_whitespace().nth(1) {
            Some("libx264") => check.libx264 = true,
            Some("libopus") => check.libopus = true,
            _ => {}
        }
    }
    check
}

fn spawn_error(e: &std::io::Error) -> FeedError {
    if e.kind() == ErrorKind::NotFound {
        FeedError::NoEncoder
    } else {
        FeedError::Spawn(e.kind())
    }
}

/// Roda `ffmpeg -hide_banner -encoders`, sem janela, e confere os codecs.
pub fn check_codecs(ffmpeg: &Path) -> Result<CodecCheck, FeedError> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| spawn_error(&e))?;
    Ok(parse_encoders(&String::from_utf8_lossy(&out.stdout)))
}

/// A linha de comando do FFmpeg: imagem pelo `stdin`, som pela porta TCP local, RTP nas portas dadas.
///
/// Cada trilha tem o seu multiplexador RTP, com a sua saída: um `tee` só para as duas segura
/// cada quadro de imagem até chegar o som do mesmo instante, e a imagem sai em grupos de dois
/// ou três quadros. Com saídas separadas, cada pacote sai assim que o seu codificador o entrega.
/// Todas as saídas são RTP, e por isso o FFmpeg escreve um SDP no `stdout`, que `spawn_encoder`
/// descarta.
pub fn encoder_args(
    p: &FeedParams,
    sound_port: u16,
    video_rtp: u16,
    audio_rtp: u16,
) -> Vec<String> {
    let size = format!("{}x{}", p.width, p.height);
    let fps = p.fps.to_string();
    let kbps = format!("{}k", p.video_kbps);
    let bufsize = format!("{}k", p.video_kbps * 2);
    let video_out = format!("rtp://127.0.0.1:{video_rtp}?pkt_size=1200");
    let audio_out = format!("rtp://127.0.0.1:{audio_rtp}?pkt_size=1200");
    let mut args: Vec<String> = Vec::new();
    let mut add = |items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));
    add(&["-hide_banner", "-loglevel", "warning"]);
    add(&["-f", "rawvideo", "-pix_fmt", "rgba", "-s", &size]);
    add(&["-framerate", &fps, "-i", "pipe:0"]);
    add(&["-f", "s16le", "-ar", "48000", "-ac", "2", "-i"]);
    add(&[&format!("tcp://127.0.0.1:{sound_port}")]);
    add(&[
        "-map",
        "0:v:0",
        "-c:v",
        "libx264",
        "-profile:v",
        "baseline",
        "-pix_fmt",
        "yuv420p",
    ]);
    add(&["-preset", "veryfast", "-tune", "zerolatency"]);
    add(&[
        "-bf",
        "0",
        "-g",
        &fps,
        "-keyint_min",
        &fps,
        "-sc_threshold",
        "0",
    ]);
    add(&["-b:v", &kbps, "-maxrate", &kbps, "-bufsize", &bufsize]);
    add(&["-f", "rtp", "-payload_type", "96", &video_out]);
    add(&[
        "-map", "1:a:0", "-c:a", "libopus", "-ar", "48000", "-ac", "2",
    ]);
    add(&["-b:a", &format!("{}k", p.audio_kbps)]);
    add(&["-f", "rtp", "-payload_type", "111", &audio_out]);
    args
}

/// O processo do FFmpeg, visto pelo alimentador.
pub(crate) trait Encoder: Send {
    /// `Some(código)` quando o processo já saiu.
    fn exited(&mut self) -> Option<Option<i32>>;
    /// Mata o processo e o recolhe. Nunca espera sem limite: quem chama pode segurar a trava
    /// do processo.
    fn kill(&mut self);
}

/// As três pontas do FFmpeg: a imagem, a porta do som e o processo.
pub(crate) struct EncoderIo {
    /// Escreve os quadros RGBA no `stdin` do FFmpeg.
    pub picture: Box<dyn Write + Send>,
    /// Porta local onde o FFmpeg vai buscar o som.
    pub sound: TcpListener,
    /// O processo, para vigiar e matar.
    pub process: Box<dyn Encoder>,
}

/// O processo real. Soltar o valor mata e recolhe o FFmpeg.
struct FfmpegProcess {
    child: Child,
}

impl Encoder for FfmpegProcess {
    fn exited(&mut self) -> Option<Option<i32>> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            Err(_) => Some(None),
        }
    }

    /// Com o processo morto (ou já encerrado, o que não é erro), espera o fim dele, que vem
    /// logo. Se o sistema recusa matar, não espera: um `wait` aí poderia não voltar nunca,
    /// com a trava do processo segura. Só recolhe, com `try_wait`, um processo que já tenha
    /// saído; um que continue vivo fica sem ser recolhido.
    fn kill(&mut self) {
        match self.child.kill() {
            Ok(()) => {
                let _ = self.child.wait();
            }
            Err(_) => {
                let _ = self.child.try_wait();
            }
        }
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Sobe o FFmpeg com `stdin` em cano, `stdout` descartado e `stderr` no log.
pub(crate) fn spawn_encoder(
    ffmpeg: &Path,
    p: &FeedParams,
    video_rtp: u16,
    audio_rtp: u16,
) -> Result<EncoderIo, FeedError> {
    let sound = TcpListener::bind("127.0.0.1:0").map_err(|e| FeedError::SoundPort(e.kind()))?;
    let sound_port = sound
        .local_addr()
        .map_err(|e| FeedError::SoundPort(e.kind()))?
        .port();
    let args = encoder_args(p, sound_port, video_rtp, audio_rtp);
    debug!(target: "live_feed::ffmpeg", "linha de comando: {args:?}");

    let mut cmd = Command::new(ffmpeg);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| spawn_error(&e))?;
    let stdin = child.stdin.take();
    let stderr = child.stderr.take();
    // Daqui em diante, qualquer saída antecipada solta o processo e o mata.
    let process = FfmpegProcess { child };
    let Some(stdin) = stdin else {
        return Err(FeedError::Spawn(ErrorKind::Other));
    };
    if let Some(stderr) = stderr {
        let spawned = std::thread::Builder::new()
            .name("live-feed-ffmpeg-log".into())
            .spawn(move || log_stderr(stderr));
        if let Err(e) = spawned {
            return Err(FeedError::Spawn(e.kind()));
        }
    }
    Ok(EncoderIo {
        picture: Box::new(stdin),
        sound,
        process: Box::new(process),
    })
}

/// Lê o `stderr` linha a linha até o cano fechar e registra no log.
fn log_stderr(stderr: std::process::ChildStderr) {
    for raw in BufReader::new(stderr).split(b'\n') {
        let Ok(raw) = raw else { break };
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if line.contains("Guessed Channel Layout") {
            debug!(target: "live_feed::ffmpeg", "{line}");
        } else {
            warn!(target: "live_feed::ffmpeg", "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FeedError, FeedParams};
    use std::net::UdpSocket;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const LISTING: &str = " V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)\n V....D libx264rgb           libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 RGB (codec h264)\n A..X.D opus                 Opus\n A....D libopus              libopus Opus (codec opus)\n";

    fn ffmpeg_bin() -> PathBuf {
        std::env::var_os("FFMPEG_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ffmpeg"))
    }

    #[test]
    fn finds_both_codecs() {
        assert_eq!(
            parse_encoders(LISTING),
            CodecCheck {
                libx264: true,
                libopus: true
            }
        );
    }

    #[test]
    fn lookalikes_do_not_count() {
        let only: String = LISTING
            .lines()
            .filter(|l| l.contains("libx264rgb") || l.contains(" opus "))
            .map(|l| format!("{l}\n"))
            .collect();
        let none = CodecCheck {
            libx264: false,
            libopus: false,
        };
        assert_eq!(parse_encoders(&only), none);
        assert_eq!(parse_encoders(""), none);
        assert!(!none.ok());
    }

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn encoder_args_have_one_rtp_output_per_track() {
        let args = encoder_args(&FeedParams::recommended(), 5004, 6000, 6002);
        let pos = |needle: &str| args.iter().position(|a| a == needle).expect(needle);
        let video = pos("rtp://127.0.0.1:6000?pkt_size=1200");
        let audio = pos("rtp://127.0.0.1:6002?pkt_size=1200");
        assert!(args.iter().all(|a| !a.contains("tee")));
        assert!(pos("0:v:0") < video && video < pos("1:a:0") && pos("1:a:0") < audio);
        assert_eq!(args[video - 1], "96");
        assert_eq!(args[audio - 1], "111");
        assert_eq!(args.iter().filter(|a| *a == "rtp").count(), 2);
    }

    #[test]
    fn args_are_the_measured_command() {
        let mut want = Vec::new();
        for line in [
            "-hide_banner -loglevel warning",
            "-f rawvideo -pix_fmt rgba -s 1280x720 -framerate 30 -i pipe:0",
            "-f s16le -ar 48000 -ac 2 -i tcp://127.0.0.1:5000",
            "-map 0:v:0 -c:v libx264 -profile:v baseline -pix_fmt yuv420p -preset veryfast -tune zerolatency",
            "-bf 0 -g 30 -keyint_min 30 -sc_threshold 0 -b:v 2500k -maxrate 2500k -bufsize 5000k",
            "-f rtp -payload_type 96 rtp://127.0.0.1:6000?pkt_size=1200",
            "-map 1:a:0 -c:a libopus -ar 48000 -ac 2 -b:a 96k",
            "-f rtp -payload_type 111 rtp://127.0.0.1:6002?pkt_size=1200",
        ] {
            want.extend(words(line));
        }
        assert_eq!(
            encoder_args(&FeedParams::recommended(), 5000, 6000, 6002),
            want
        );
    }

    #[test]
    fn other_params_reach_the_command() {
        let p = FeedParams {
            width: 640,
            height: 360,
            fps: 25,
            video_kbps: 1000,
            audio_kbps: 64,
        };
        let args = encoder_args(&p, 5000, 6000, 6002);
        for pair in [
            ["-s", "640x360"],
            ["-framerate", "25"],
            ["-g", "25"],
            ["-keyint_min", "25"],
            ["-b:v", "1000k"],
            ["-maxrate", "1000k"],
            ["-bufsize", "2000k"],
            ["-b:a", "64k"],
        ] {
            assert!(
                args.windows(2).any(|w| w[0] == pair[0] && w[1] == pair[1]),
                "faltou {pair:?} em {args:?}"
            );
        }
    }

    #[test]
    fn missing_binary_is_no_encoder() {
        let nope = Path::new("definitely-not-a-real-ffmpeg-binary");
        assert_eq!(check_codecs(nope), Err(FeedError::NoEncoder));
        assert!(matches!(
            spawn_encoder(nope, &FeedParams::recommended(), 6000, 6002),
            Err(FeedError::NoEncoder)
        ));
    }

    #[test]
    #[ignore]
    fn real_ffmpeg_lists_both_codecs() {
        let check = check_codecs(&ffmpeg_bin()).expect("ffmpeg roda");
        assert!(check.ok(), "{check:?}");
    }

    #[test]
    #[ignore]
    fn real_ffmpeg_is_killed_and_reaped() {
        let a = UdpSocket::bind("127.0.0.1:0").expect("porta a");
        let b = UdpSocket::bind("127.0.0.1:0").expect("porta b");
        let pa = a.local_addr().expect("addr a").port();
        let pb = b.local_addr().expect("addr b").port();
        let mut io = spawn_encoder(&ffmpeg_bin(), &FeedParams::recommended(), pa, pb)
            .unwrap_or_else(|e| panic!("spawn falhou: {e}"));
        assert_eq!(io.process.exited(), None);
        io.process.kill();
        let deadline = Instant::now() + Duration::from_secs(5);
        while io.process.exited().is_none() {
            assert!(Instant::now() < deadline, "o processo não saiu a tempo");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
