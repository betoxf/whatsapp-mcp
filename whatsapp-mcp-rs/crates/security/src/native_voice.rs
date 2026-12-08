//! Turning audio into a WhatsApp voice note without ffmpeg (feature
//! `native-voice`): symphonia decodes, rubato resamples to 48 kHz, libopus
//! (built from source and linked statically) encodes, and the ogg crate
//! writes the container. Everything runs in memory on bytes already read
//! and checked, so no other file can be opened.

use std::io::Cursor;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// Opus always runs at 48 kHz here; one packet is 20 ms.
const RATE: u32 = 48_000;
const FRAME: usize = 960;
/// Packets per Ogg page: about one second, as ffmpeg writes them.
const PACKETS_PER_PAGE: u64 = 50;
const SERIAL: u32 = 0x5741_7631;
/// How long one conversion may run, as for ffmpeg.
const LIMIT: Duration = Duration::from_secs(120);

/// Converts audio (mp3, m4a/mp4/mov AAC or ALAC, wav, aiff, caf, flac, Ogg
/// Vorbis, webm/mkv with Vorbis or Opus) into an Ogg Opus voice note: mono,
/// 48 kHz, 32 kbit/s, VoIP mode, no metadata, like the ffmpeg path. Stereo is
/// averaged (ffmpeg's mix is about 3 dB louder) and AAC priming is kept.
/// Gives up after the same 2 minutes ffmpeg is allowed.
pub fn to_voice_note(data: &[u8]) -> Result<Vec<u8>> {
    let deadline = Instant::now() + LIMIT;
    let mss = MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default());
    let mut format = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| anyhow!("could not convert the audio: unknown format ({e})"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("could not convert the audio: no sound in the file"))?;
    let track_id = track.id;
    let Some(CodecParameters::Audio(params)) = track.codec_params.clone() else {
        bail!("could not convert the audio: no sound in the file");
    };

    let mut sink = Sink::new(params.sample_rate.unwrap_or(RATE))?;
    let mut mono = Vec::new();
    if params.codec == CODEC_ID_OPUS {
        // Symphonia demuxes Opus but cannot decode it; libopus can, and mixes
        // down to mono at 48 kHz by itself
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)?;
        let mut pcm = vec![0f32; 5760]; // 120 ms, the longest Opus packet
        while let Some(packet) = next_packet(&mut *format, deadline)? {
            if packet.track_id == track_id
                && let Ok(n) = decoder.decode_float(&packet.data, &mut pcm, false)
            {
                sink.push(RATE, &pcm[..n])?;
            }
        }
    } else {
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &AudioDecoderOptions::default())
            .map_err(|e| anyhow!("could not convert the audio: {e}"))?;
        let mut interleaved: Vec<f32> = Vec::new();
        while let Some(packet) = next_packet(&mut *format, deadline)? {
            if packet.track_id != track_id {
                continue;
            }
            let buf = match decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(DecodeError::DecodeError(_)) => continue, // skip a damaged packet
                Err(e) => bail!("could not convert the audio: {e}"),
            };
            let channels = buf.spec().channels().count().max(1);
            let rate = buf.spec().rate();
            buf.copy_to_vec_interleaved(&mut interleaved);
            mono.clear();
            mono.extend(
                interleaved
                    .chunks_exact(channels)
                    .map(|f| f.iter().sum::<f32>() / channels as f32),
            );
            sink.push(rate, &mono)?;
        }
    }
    sink.finish()
}

fn next_packet(
    format: &mut dyn symphonia::core::formats::FormatReader,
    deadline: Instant,
) -> Result<Option<symphonia::core::packet::Packet>> {
    if Instant::now() > deadline {
        bail!("could not convert the audio: it took longer than 2 minutes");
    }
    match format.next_packet() {
        Ok(p) => Ok(p),
        Err(DecodeError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(anyhow!("could not convert the audio: {e}")),
    }
}

/// Mono samples at the source rate in, Ogg Opus out.
struct Sink {
    rate: u32,
    resampler: Option<Resampler48>,
    encoder: OggOpus,
}

impl Sink {
    fn new(rate: u32) -> Result<Self> {
        Ok(Sink {
            rate,
            resampler: None,
            encoder: OggOpus::new(rate)?,
        })
    }

    fn push(&mut self, rate: u32, samples: &[f32]) -> Result<()> {
        if rate == 0 {
            bail!("could not convert the audio: no sample rate");
        }
        if self.resampler.is_none() && self.encoder.samples == 0 {
            self.rate = rate;
        } else if rate != self.rate {
            bail!("could not convert the audio: the sample rate changes inside the file");
        }
        if rate == RATE {
            return self.encoder.push(samples);
        }
        if self.resampler.is_none() {
            self.resampler = Some(Resampler48::new(rate)?);
        }
        let encoder = &mut self.encoder;
        self.resampler
            .as_mut()
            .expect("set above")
            .push(samples, |out| encoder.push(out))
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        if let Some(resampler) = self.resampler.take() {
            let encoder = &mut self.encoder;
            resampler.finish(|out| encoder.push(out))?;
        }
        self.encoder.finish()
    }
}

/// Streams mono audio to 48 kHz, dropping the filter delay at the start and
/// the padding at the end.
struct Resampler48 {
    inner: Fft<f32>,
    queue: Vec<f32>,
    out: Vec<f32>,
    skip: usize,
    taken_in: u64,
    given_out: u64,
    ratio: f64,
}

impl Resampler48 {
    fn new(rate: u32) -> Result<Self> {
        let inner = Fft::<f32>::new(rate as usize, RATE as usize, 1024, 1, FixedSync::Input)
            .context("could not convert the audio: unsupported sample rate")?;
        let out = vec![0.0; inner.output_frames_max()];
        let skip = inner.output_delay();
        Ok(Resampler48 {
            inner,
            queue: Vec::new(),
            out,
            skip,
            taken_in: 0,
            given_out: 0,
            ratio: RATE as f64 / rate as f64,
        })
    }

    fn push(&mut self, samples: &[f32], mut emit: impl FnMut(&[f32]) -> Result<()>) -> Result<()> {
        self.taken_in += samples.len() as u64;
        self.queue.extend_from_slice(samples);
        let mut used = 0;
        while self.queue.len() - used >= self.inner.input_frames_next() {
            let n = self.inner.input_frames_next();
            used += self.run(used, n, None, None, &mut emit)?;
        }
        self.queue.drain(..used);
        Ok(())
    }

    fn finish(mut self, mut emit: impl FnMut(&[f32]) -> Result<()>) -> Result<()> {
        let want = (self.taken_in as f64 * self.ratio).round() as u64;
        let rest = self.queue.len();
        let mut partial = Some(rest);
        while self.given_out < want {
            let n = self.inner.input_frames_next();
            self.queue.resize(n.max(rest), 0.0);
            self.run(0, n, partial, Some(want), &mut emit)?;
            partial = Some(0); // then silence, to flush the filter
        }
        Ok(())
    }

    /// Runs one chunk; returns the input frames it used.
    fn run(
        &mut self,
        from: usize,
        n: usize,
        partial_len: Option<usize>,
        limit: Option<u64>,
        emit: &mut impl FnMut(&[f32]) -> Result<()>,
    ) -> Result<usize> {
        let input = InterleavedSlice::new(&self.queue[from..from + n], 1, n)
            .map_err(|e| anyhow!("resampler: {e}"))?;
        let frames = self.out.len();
        let mut output = InterleavedSlice::new_mut(&mut self.out, 1, frames)
            .map_err(|e| anyhow!("resampler: {e}"))?;
        let indexing = partial_len.map(|p| Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(p),
            active_channels_mask: None,
        });
        let (used, made) = self
            .inner
            .process_into_buffer(&input, &mut output, indexing.as_ref())
            .map_err(|e| anyhow!("resampler: {e}"))?;
        let mut produced = &self.out[..made];
        let skip = self.skip.min(produced.len());
        produced = &produced[skip..];
        self.skip -= skip;
        if let Some(limit) = limit {
            let room = limit.saturating_sub(self.given_out) as usize;
            produced = &produced[..produced.len().min(room)];
        }
        self.given_out += produced.len() as u64;
        emit(produced)?;
        Ok(used)
    }
}

/// Encodes 48 kHz mono into Ogg Opus pages.
struct OggOpus {
    encoder: opus::Encoder,
    writer: PacketWriter<'static, Vec<u8>>,
    pending: Vec<f32>,
    pre_skip: u64,
    /// Real samples pushed (without the padding at the end).
    samples: u64,
    /// Samples encoded so far, padding included.
    encoded: u64,
    packets: u64,
    held: Option<Vec<u8>>,
    buf: Vec<u8>,
}

impl OggOpus {
    fn new(input_rate: u32) -> Result<Self> {
        let mut encoder = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)?;
        encoder.set_bitrate(opus::Bitrate::Bits(32_000))?;
        let pre_skip = encoder.get_lookahead()? as u64;

        let mut writer = PacketWriter::new(Vec::new());
        let mut head = b"OpusHead".to_vec();
        head.push(1); // version
        head.push(1); // channels
        head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
        head.extend_from_slice(&input_rate.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // mapping family: mono/stereo
        writer.write_packet(head, SERIAL, PacketWriteEndInfo::EndPage, 0)?;

        let vendor = format!("libopus {}", opus::version());
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor.as_bytes());
        tags.extend_from_slice(&0u32.to_le_bytes()); // no comments
        writer.write_packet(tags, SERIAL, PacketWriteEndInfo::EndPage, 0)?;

        Ok(OggOpus {
            encoder,
            writer,
            pending: Vec::with_capacity(FRAME),
            pre_skip,
            samples: 0,
            encoded: 0,
            packets: 0,
            held: None,
            buf: vec![0; 4000],
        })
    }

    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.samples += samples.len() as u64;
        self.feed(samples)
    }

    fn feed(&mut self, mut samples: &[f32]) -> Result<()> {
        while !samples.is_empty() {
            let take = (FRAME - self.pending.len()).min(samples.len());
            self.pending.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.pending.len() == FRAME {
                let n = self.encoder.encode_float(&self.pending, &mut self.buf)?;
                self.pending.clear();
                self.encoded += FRAME as u64;
                // Hold one packet back: the last one ends the stream
                if let Some(prev) = self.held.replace(self.buf[..n].to_vec()) {
                    self.write(prev, false)?;
                }
            }
        }
        Ok(())
    }

    fn write(&mut self, packet: Vec<u8>, last: bool) -> Result<()> {
        self.packets += 1;
        let (end, granule) = if last {
            (PacketWriteEndInfo::EndStream, self.pre_skip + self.samples)
        } else if self.packets.is_multiple_of(PACKETS_PER_PAGE) {
            (PacketWriteEndInfo::EndPage, self.packets * FRAME as u64)
        } else {
            (
                PacketWriteEndInfo::NormalPacket,
                self.packets * FRAME as u64,
            )
        };
        self.writer.write_packet(packet, SERIAL, end, granule)?;
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<u8>> {
        if self.samples == 0 {
            bail!("could not convert the audio: no sound in the file");
        }
        // Push the encoder's look-ahead out with silence, then fill the frame
        let mut pad = self.pre_skip as usize;
        pad += (FRAME - (self.pending.len() + pad) % FRAME) % FRAME;
        self.feed(&vec![0.0; pad])?;
        let last = self.held.take().expect("at least one packet was encoded");
        self.write(last, true)?;
        debug_assert!(self.encoded >= self.pre_skip + self.samples);
        Ok(self.writer.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::tests::ogg_opus_seconds;

    /// A 16-bit PCM WAV file with a 440 Hz tone in every channel.
    fn wav(rate: u32, channels: u16, seconds: f32) -> Vec<u8> {
        let frames = (rate as f32 * seconds) as u32;
        let data_len = frames * channels as u32 * 2;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            for _ in 0..channels {
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
        out
    }

    /// Decodes the voice note back and returns its RMS level (0..1).
    fn level(ogg: &[u8]) -> f32 {
        let mut reader = ogg::reading::PacketReader::new(Cursor::new(ogg));
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
        let (mut pcm, mut sum, mut n) = (vec![0f32; 5760], 0f64, 0usize);
        let mut index = 0;
        while let Some(packet) = reader.read_packet().unwrap() {
            index += 1;
            if index <= 2 {
                continue; // OpusHead, OpusTags
            }
            let got = decoder.decode_float(&packet.data, &mut pcm, false).unwrap();
            sum += pcm[..got].iter().map(|s| (*s as f64).powi(2)).sum::<f64>();
            n += got;
        }
        (sum / n.max(1) as f64).sqrt() as f32
    }

    #[test]
    fn converts_wav_at_several_rates() {
        for (rate, channels) in [
            (44_100, 2),
            (48_000, 1),
            (16_000, 1),
            (96_000, 2),
            (8_000, 1),
        ] {
            let ogg = to_voice_note(&wav(rate, channels, 2.0)).unwrap();
            assert_eq!(&ogg[..4], b"OggS");
            assert_eq!(&ogg[28..36], b"OpusHead");
            assert_eq!(ogg[37], 1, "not mono");
            let secs = ogg_opus_seconds(&ogg).unwrap();
            assert!((secs - 2.0).abs() < 0.01, "{rate} Hz: {secs} s");
            // A tone at 8000/32768 has an RMS of about 0.17
            let rms = level(&ogg);
            assert!((0.12..0.22).contains(&rms), "{rate} Hz: level {rms}");
        }
    }

    #[test]
    fn short_and_odd_lengths() {
        for secs in [0.001, 0.02, 0.0213, 1.0] {
            let ogg = to_voice_note(&wav(44_100, 1, secs)).unwrap();
            let got = ogg_opus_seconds(&ogg).unwrap();
            assert!((got - secs as f64).abs() < 0.001, "{secs}: {got}");
        }
    }

    #[test]
    fn refuses_what_is_not_audio() {
        for data in [
            &b""[..],
            b"#EXTM3U\n#EXTINF:1,\n/etc/hosts\n",
            b"ffconcat version 1.0\nfile '/etc/hosts'\n",
            &[0x55; 4096],
            &wav(44_100, 1, 1.0)[..44], // header only, no sound
        ] {
            assert!(
                to_voice_note(data).is_err(),
                "{:?}",
                &data[..data.len().min(12)]
            );
        }
    }
}
