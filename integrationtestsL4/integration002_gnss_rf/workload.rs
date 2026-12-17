use crate::{audio, ms, Phase};
use caracal_evo::sd;
use core::{fmt::Write, sync::atomic::Ordering::Relaxed};
use embassy_stm32::{
    sdmmc::{
        sd::{CmdBlock, StorageDevice},
        Sdmmc,
    },
    time::Hertz,
};
use embassy_time::{Duration, Instant, Timer};
use exfat_slim::asynchronous::{
    file::{File, OpenOptions},
    file_system::FileSystem,
};
use integration_test_l4_002_gnss_rf::*;
use raylar_crcl_encoder_service::{ChannelEncoder, ChannelTransform, Completion};
use raylar_drivers::storage::{detect_exfat_volume, PartitionedBlockDevice};
use raylar_flac_encoder_service::Encoder;
use static_cell::{ConstStaticCell, StaticCell};

type Fs = FileSystem<PartitionedBlockDevice<sd::L4Sd<'static, 'static>>, 512, 1>;
pub struct Storage {
    fs: Fs,
    root: heapless::String<40>,
}
static CMD: StaticCell<CmdBlock> = StaticCell::new();
static PCM: ConstStaticCell<[i32; BLOCK * 4]> = ConstStaticCell::new([0; BLOCK * 4]);
static REFERENCE: ConstStaticCell<[i32; FLAC_BLOCK]> = ConstStaticCell::new([0; FLAC_BLOCK]);
static OUTPUT: ConstStaticCell<[u8; 2048]> = ConstStaticCell::new([0; 2048]);
// Taken once, then lent to each state without moving large arrays through futures.
static mut BUFFERS: Option<Buffers> = None;
struct Buffers {
    pcm: &'static mut [i32; BLOCK * 4],
    reference: &'static mut [i32; FLAC_BLOCK],
    output: &'static mut [u8; 2048],
}
const DUMMY_BYTES: u64 = 4 * 1024 * 1024;

pub async fn mount(sdmmc: &'static mut Sdmmc<'static>) -> Storage {
    let card = StorageDevice::new_sd_card(sdmmc, CMD.init(CmdBlock::new()), Hertz(24_000_000))
        .await
        .unwrap();
    let serial = card.card().cid.serial();
    let mut raw = sd::L4Sd::new(card);
    let volume = detect_exfat_volume(&mut raw).await.unwrap();
    let mut fs: Fs = FileSystem::new(PartitionedBlockDevice::new(raw, volume));
    Phase(fs.mount()).await.unwrap();
    let (_, free, _) = Phase(fs.space_info()).await.unwrap();
    // Two bounded recording files plus the dummy arena; no unbounded accumulation.
    let audio_reserve =
        crate::setting(env!("RF_STATE_SECONDS")) * u64::from(RATE) * 12 + 2 * 1024 * 1024;
    defmt::assert!(
        free > DUMMY_BYTES + audio_reserve,
        "RFTEST insufficient free space"
    );
    sd::WRITE_ALLOWED.store(true, Relaxed);
    let mut root = heapless::String::<40>::new();
    for n in 0..4096 {
        root.clear();
        write!(root, "/rf-test-{n:04}").unwrap();
        if !Phase(fs.exists(&root)).await.unwrap() {
            break;
        }
        defmt::assert!(n < 4095, "RFTEST no unused test directory");
    }
    Phase(fs.create_directory(&root)).await.unwrap();
    unsafe {
        BUFFERS = Some(Buffers {
            pcm: PCM.take(),
            reference: REFERENCE.take(),
            output: OUTPUT.take(),
        });
    }
    defmt::info!(
        "RFTEST storage ms={} serial={} root={} free_bytes={} dummy_bytes={}",
        ms(),
        serial,
        root.as_str(),
        free,
        DUMMY_BYTES
    );
    Storage { fs, root }
}
fn path(s: &Storage, name: &str) -> heapless::String<64> {
    let mut p = heapless::String::new();
    write!(p, "{}/{}", s.root, name).unwrap();
    p
}
pub async fn prepare_dummy(s: &mut Storage) -> File {
    let p = path(s, "dummy.bin");
    let mut f = Phase(s.fs.open(&p, OpenOptions::new().write(true).create_new(true)))
        .await
        .unwrap();
    let mut bytes = [0u8; 2048];
    let mut rng = 0x91af_753du32;
    for b in &mut bytes {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        *b = rng as u8;
    }
    for _ in 0..DUMMY_BYTES / 2048 {
        Phase(f.write(&mut s.fs, &bytes)).await.unwrap();
    }
    Phase(f.flush(&mut s.fs)).await.unwrap();
    Phase(f.seek(&mut s.fs, 0)).await.unwrap();
    f
}
pub async fn open_audio(s: &mut Storage, cycle: u32) -> (File, File) {
    let a = path(s, "mic1.flac");
    let b = path(s, "array.crcl");
    let options = OpenOptions::new().write(true).create(true).truncate(true);
    let flac = Phase(s.fs.open(&a, options.clone())).await.unwrap();
    let crcl = Phase(s.fs.open(&b, options)).await.unwrap();
    defmt::info!(
        "RFTEST files ms={} cycle={} reference={} spatial={}",
        ms(),
        cycle,
        a.as_str(),
        b.as_str()
    );
    (flac, crcl)
}

pub async fn cpu(deadline: Instant) {
    let mut state = 0xa197_e42bu32;
    let mut iterations = 0u64;
    let begun = Instant::now();
    // About 2 ms per cooperative slice. UART IRQs and timers remain enabled.
    while Instant::now() < deadline {
        let until = (Instant::now() + Duration::from_millis(2)).min(deadline);
        while Instant::now() < until {
            for _ in 0..64 {
                state = core::hint::black_box(
                    state
                        .rotate_left(7)
                        .wrapping_mul(1_664_525)
                        .wrapping_add(1_013_904_223),
                );
            }
            iterations += 64;
        }
        embassy_futures::yield_now().await;
    }
    defmt::info!(
        "RFTEST cpu ms={} cycle={} mode=2 iterations={} elapsed_ms={} checksum={}",
        ms(),
        crate::CYCLE.load(Relaxed),
        iterations,
        (Instant::now() - begun).as_millis(),
        state
    );
}

pub async fn dummy(s: &mut Storage, f: &mut File, deadline: Instant) {
    let kib = crate::setting(env!("RF_DUMMY_KIB_S"));
    let interval = Duration::from_micros(2_000_000 / kib);
    let mut next = Instant::now();
    let mut position = 0u64;
    let mut total = 0u64;
    let mut max_us = 0;
    let mut late = 0u32;
    let mut bytes = [0u8; 2048];
    while Instant::now() < deadline {
        bytes[..8].copy_from_slice(&total.to_le_bytes());
        // Change every sector on each write, avoiding a constant all-zero pattern.
        for (i, b) in bytes[8..].iter_mut().enumerate() {
            *b = ((total / 2048) as u8)
                .wrapping_add(i as u8)
                .wrapping_mul(73);
        }
        let start = Instant::now();
        Phase(f.write(&mut s.fs, &bytes)).await.unwrap();
        max_us = max_us.max((Instant::now() - start).as_micros());
        position += 2048;
        total += 2048;
        if position == DUMMY_BYTES {
            Phase(f.seek(&mut s.fs, 0)).await.unwrap();
            position = 0;
        }
        next += interval;
        if Instant::now() > next {
            late += 1;
            next = Instant::now();
        }
        Timer::at(next.min(deadline)).await;
    }
    Phase(f.flush(&mut s.fs)).await.unwrap();
    Phase(f.seek(&mut s.fs, 0)).await.unwrap();
    defmt::info!(
        "RFTEST dummy ms={} cycle={} mode=4 bytes={} max_write_us={} late={}",
        ms(),
        crate::CYCLE.load(Relaxed),
        total,
        max_us,
        late
    );
}

pub async fn audio(s: &mut Storage, mut files: Option<(File, File)>, deadline: Instant) {
    // Only this thread task accesses these buffers; capture owns its separate DMA rings.
    let buffers = unsafe { (&mut *core::ptr::addr_of_mut!(BUFFERS)).as_mut().unwrap() };
    let Buffers {
        pcm,
        reference,
        output,
    } = buffers;
    let mut flac = Encoder::new(FLAC_CONFIG).unwrap();
    let mut crcl = ChannelEncoder::<4>::new(SPATIAL_CONFIG).unwrap();
    let mut reference_bytes = 0u64;
    let mut spatial_bytes = 0u64;
    let mut frames = 0u64;
    let mut ref_used = 0;
    let mut codec_us = 0u64;
    let mut write_us = 0u64;
    let mut max_write_us = 0u64;
    if let Some((a, b)) = &mut files {
        let n = flac
            .header(
                *output,
                &["TITLE=L4 GNSS RF interference test; monotonic time only"],
            )
            .unwrap();
        Phase(a.write(&mut s.fs, &output[..n])).await.unwrap();
        reference_bytes += n as u64;
        let header = recording_header(
            crate::CYCLE.load(Relaxed),
            crate::setting(env!("RF_STATE_SECONDS")) * u64::from(RATE),
            Instant::now().as_micros(),
        );
        let n = crcl.header(&header, *output).unwrap();
        Phase(b.write(&mut s.fs, &output[..n])).await.unwrap();
        spatial_bytes += n as u64;
    }
    // Finish complete codec blocks before ending the state.
    while Instant::now() < deadline || ref_used != 0 {
        for chunk in pcm.chunks_exact_mut(audio::HALF * 4) {
            let packet = embassy_time::with_timeout(Duration::from_secs(2), audio::PCM.receive())
                .await
                .expect("RFTEST PCM stalled");
            chunk.copy_from_slice(&packet);
        }
        for i in 0..BLOCK {
            reference[ref_used + i] = pcm[i * 4];
        }
        ref_used += BLOCK;
        let begun = Instant::now();
        let mut transform = ChannelTransform::<4>::new(&mut pcm[..], SPATIAL_CONFIG).unwrap();
        while !transform.advance(128).unwrap() {
            embassy_futures::yield_now().await;
        }
        let n = crcl.data(transform, *output).unwrap();
        codec_us += (Instant::now() - begun).as_micros();
        let start = Instant::now();
        if let Some((_, b)) = &mut files {
            Phase(b.write(&mut s.fs, &output[..n])).await.unwrap();
        }
        let elapsed = (Instant::now() - start).as_micros();
        write_us += elapsed;
        max_write_us = max_write_us.max(elapsed);
        spatial_bytes += n as u64;
        crcl.commit_data(BLOCK).unwrap();
        if ref_used == FLAC_BLOCK {
            let begun = Instant::now();
            let mut analysis = flac.analyze(&reference[..]).unwrap();
            while !analysis.advance(128) {
                embassy_futures::yield_now().await;
            }
            let frame = flac.encode_analyzed(analysis, *output).unwrap();
            codec_us += (Instant::now() - begun).as_micros();
            let start = Instant::now();
            if let Some((a, _)) = &mut files {
                Phase(a.write(&mut s.fs, &output[..frame.bytes]))
                    .await
                    .unwrap();
            }
            let elapsed = (Instant::now() - start).as_micros();
            write_us += elapsed;
            max_write_us = max_write_us.max(elapsed);
            reference_bytes += frame.bytes as u64;
            flac.commit(frame).unwrap();
            ref_used = 0;
        }
        frames += BLOCK as u64;
    }
    audio::STOP.store(true, Relaxed);
    if let Some((mut a, mut b)) = files {
        let n = crcl
            .end(reference_bytes, [0; 32], Completion::EarlyStop, *output)
            .unwrap();
        Phase(b.write(&mut s.fs, &output[..n])).await.unwrap();
        // Update STREAMINFO with the final sample count and frame sizes.
        let n = flac
            .header(
                *output,
                &["TITLE=L4 GNSS RF interference test; monotonic time only"],
            )
            .unwrap();
        Phase(a.seek(&mut s.fs, 0)).await.unwrap();
        Phase(a.write(&mut s.fs, &output[..n])).await.unwrap();
        Phase(a.close(&mut s.fs)).await.unwrap();
        Phase(b.close(&mut s.fs)).await.unwrap();
    }
    defmt::info!("RFTEST codec ms={} cycle={} mode={} frames={} reference_bytes={} spatial_bytes={} codec_us={} write_us={} max_write_us={}",
        ms(),crate::CYCLE.load(Relaxed),crate::MODE.load(Relaxed),frames,reference_bytes,spatial_bytes,codec_us,write_us,max_write_us);
}
