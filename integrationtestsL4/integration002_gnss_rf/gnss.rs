use crate::{ms, CYCLE, MODE};
use core::{
    fmt::Write as _,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};
use defmt::{info, warn};
use embassy_executor::Spawner;
use embassy_stm32::{
    bind_interrupts,
    exti::ExtiInput,
    gpio::Pull,
    mode::Async,
    peripherals,
    usart::{self, BufferedUart, BufferedUartRx, BufferedUartTx},
    Peri,
};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::{with_timeout, Duration, Instant, Timer};
use embedded_io_async::{Read, Write};
use integration_test_l4_002_gnss_rf::*;
use static_cell::ConstStaticCell;

pub static READY: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static RX: ConstStaticCell<[u8; 4096]> = ConstStaticCell::new([0; 4096]);
static TX: ConstStaticCell<[u8; 256]> = ConstStaticCell::new([0; 256]);
static UART_ERRORS: AtomicU32 = AtomicU32::new(0);
static RX_BYTES: AtomicU32 = AtomicU32::new(0);
static FRAME_ERRORS: AtomicU32 = AtomicU32::new(0);
static SEEN: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
static NAK: AtomicU32 = AtomicU32::new(0);
const JOBS: [(u8, u8, &str); 6] = [
    (10, 0x38, "MON_RF"),
    (10, 0x31, "MON_SPAN"),
    (10, 9, "MON_HW"),
    (10, 11, "MON_HW2"),
    (1, 7, "NAV_PVT"),
    (1, 0x35, "NAV_SAT"),
];
bind_interrupts!(struct Irqs {
    USART2 => usart::BufferedInterruptHandler<peripherals::USART2>;
    EXTI9_5 => embassy_stm32::exti::InterruptHandler<embassy_stm32::interrupt::typelevel::EXTI9_5>;
});

pub fn start(
    spawner: Spawner,
    uart: Peri<'static, peripherals::USART2>,
    tx: Peri<'static, peripherals::PA2>,
    rx: Peri<'static, peripherals::PA3>,
    pps: Peri<'static, peripherals::PB5>,
    exti: Peri<'static, peripherals::EXTI5>,
) {
    let mut config = usart::Config::default();
    config.baudrate = 38400;
    config.rx_pull = Pull::Down;
    config.eager_reads = Some(1);
    let uart = BufferedUart::new(uart, rx, tx, TX.take(), RX.take(), Irqs, config).unwrap();
    spawner.spawn(run(uart).unwrap());
    spawner.spawn(pps_task(ExtiInput::new(pps, exti, Pull::None, Irqs)).unwrap());
}
#[embassy_executor::task]
async fn pps_task(mut pin: ExtiInput<'static, Async>) {
    let mut count = 0u32;
    let mut last = 0u64;
    loop {
        pin.wait_for_rising_edge().await;
        let now = Instant::now().as_micros();
        count = count.wrapping_add(1);
        info!(
            "RFTEST pps ms={} cycle={} mode={} seq={} mono_us={} delta_us={}",
            ms(),
            CYCLE.load(Relaxed),
            MODE.load(Relaxed),
            count,
            now,
            if last == 0 { 0 } else { now - last }
        );
        last = now;
    }
}
async fn send(uart: &mut BufferedUart<'_>, bytes: &[u8]) {
    with_timeout(Duration::from_secs(1), uart.write_all(bytes))
        .await
        .unwrap()
        .unwrap();
    with_timeout(Duration::from_secs(1), uart.flush())
        .await
        .unwrap()
        .unwrap();
}
async fn configure(
    uart: &mut BufferedUart<'_>,
    bytes: &[u8],
    id: u8,
    framer: &mut BoundedFramer<2048>,
) {
    send(uart, bytes).await;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut raw = [0u8; 128];
    loop {
        defmt::assert!(
            Instant::now() < deadline,
            "RFTEST GNSS configuration ACK timeout"
        );
        match with_timeout(Duration::from_millis(100), uart.read(&mut raw)).await {
            Ok(Ok(n)) => {
                for b in &raw[..n] {
                    if let Some(Frame::Ubx {
                        class: 5,
                        id: ack,
                        payload: p,
                    }) = framer.push(*b)
                    {
                        if p == [6, id] {
                            info!("RFTEST config ms={} command={} ack={}", ms(), id, ack);
                            defmt::assert!(ack == 1, "RFTEST GNSS rejected configuration");
                            return;
                        }
                    }
                }
            }
            Ok(Err(_)) => {
                framer.reset();
            }
            Err(_) => {}
        }
    }
}

async fn query(
    uart: &mut BufferedUart<'_>,
    command: &[u8],
    class: u8,
    id: u8,
    framer: &mut BoundedFramer<2048>,
) -> heapless::Vec<u8, 64> {
    send(uart, command).await;
    let until = Instant::now() + Duration::from_secs(3);
    let mut raw = [0; 128];
    while Instant::now() < until {
        if let Ok(Ok(n)) = with_timeout(Duration::from_millis(100), uart.read(&mut raw)).await {
            for byte in &raw[..n] {
                if let Some(Frame::Ubx {
                    class: c,
                    id: i,
                    payload,
                }) = framer.push(*byte)
                {
                    if c == class && i == id {
                        return heapless::Vec::from_slice(payload)
                            .expect("RFTEST configuration reply too large");
                    }
                }
            }
        }
    }
    defmt::panic!(
        "RFTEST configuration readback timeout class={} id={}",
        class,
        id
    );
}

#[embassy_executor::task]
async fn run(mut uart: BufferedUart<'static>) {
    let mut framer = BoundedFramer::<2048>::default();
    let mut raw = [0u8; 128];
    let mut attempt = 0usize;
    let (m10, baud) = 'discovery: loop {
        let baud = [38400, 9600, 115200, 57600, 19200, 230400, 4800][attempt % 7];
        attempt += 1;
        uart.set_baudrate(baud).unwrap();
        framer.reset();
        // Drop any bytes buffered from the previous host baud before polling identity.
        let drain_until = Instant::now() + Duration::from_millis(200);
        while Instant::now() < drain_until {
            if !matches!(
                with_timeout(Duration::from_millis(10), uart.read(&mut raw)).await,
                Ok(Ok(_))
            ) {
                break;
            }
        }
        info!(
            "RFTEST discovery ms={} baud={} attempt={}",
            ms(),
            baud,
            attempt
        );
        send(&mut uart, &poll(10, 4)).await;
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            match with_timeout(Duration::from_millis(100), uart.read(&mut raw)).await {
                Ok(Ok(n)) => {
                    for b in &raw[..n] {
                        if let Some(Frame::Ubx {
                            class: 10,
                            id: 4,
                            payload: p,
                        }) = framer.push(*b)
                        {
                            if let Some(v) = version(p) {
                                info!(
                                    "RFTEST version ms={} baud={} sw={} hw={}",
                                    ms(),
                                    baud,
                                    v.software,
                                    v.hardware
                                );
                                let mut prot = 0u32;
                                for ext in v.extensions.chunks_exact(30) {
                                    if let Some(s) = ascii_field(ext) {
                                        info!("RFTEST extension ms={} text={}", ms(), s);
                                        if let Some(n) = s
                                            .strip_prefix("PROTVER=")
                                            .and_then(|s| s.split('.').next())
                                            .and_then(|s| s.parse::<u32>().ok())
                                        {
                                            prot = n;
                                        }
                                    }
                                }
                                let m10 = v.hardware.starts_with("000A") || prot >= 34;
                                defmt::assert!(
                                    m10 || v.hardware.starts_with("0008")
                                        || (15..=23).contains(&prot),
                                    "RFTEST requires M8 or M10"
                                );
                                break 'discovery (m10, baud);
                            }
                        }
                    }
                }
                Ok(Err(_)) => framer.reset(),
                Err(_) => {}
            }
        }
    };
    // Volatile changes only. Keep baud and constellation selection unchanged.
    if m10 {
        // RAM VALSET: FULL, UBX on, NMEA off, measurement 1000ms, nav rate 1.
        // Some newer firmware removed CFG-ITFM. Set baseline independently so
        // unsupported monitor configuration cannot reject the whole transaction.
        configure(&mut uart, &M10_PROFILE, 0x8a, &mut framer).await;
        let profile = query(&mut uart, &M10_PROFILE_GET, 6, 0x8b, &mut framer).await;
        defmt::assert!(
            profile_matches(&profile),
            "RFTEST M10 profile readback mismatch"
        );
        info!(
            "RFTEST profile ms={} verified=true power=full rate_ms=1000 nmea=false",
            ms()
        );
        let itfm: [u8; 17] = packet(6, 0x8a, &[0, 1, 0, 0, 0x0d, 0, 0x41, 0x10, 1]);
        send(&mut uart, &itfm).await;
    } else {
        let mut port = [0u8; 20];
        port[0] = 1;
        port[4..8].copy_from_slice(&0x8d0u32.to_le_bytes());
        port[8..12].copy_from_slice(&baud.to_le_bytes());
        port[12] = 3;
        port[14] = 1;
        let command: [u8; 28] = packet(6, 0, &port);
        configure(&mut uart, &command, 0, &mut framer).await;
        configure(
            &mut uart,
            &packet::<10>(6, 0x11, &[8, 0]),
            0x11,
            &mut framer,
        )
        .await;
        configure(
            &mut uart,
            &packet::<14>(6, 8, &[0xe8, 3, 1, 0, 0, 0]),
            8,
            &mut framer,
        )
        .await;
        let rxm = query(&mut uart, &poll(6, 0x11), 6, 0x11, &mut framer).await;
        defmt::assert!(
            rxm.len() == 2 && rxm[1] == 0,
            "RFTEST M8 power readback mismatch"
        );
        let rate = query(&mut uart, &poll(6, 8), 6, 8, &mut framer).await;
        defmt::assert!(
            rate.len() == 6 && u16_at(&rate, 0) == 1000 && u16_at(&rate, 2) == 1,
            "RFTEST M8 rate readback mismatch"
        );
        // Preserve thresholds, algorithm bits and antenna configuration.
        let mut itfm = query(&mut uart, &poll(6, 0x39), 6, 0x39, &mut framer).await;
        defmt::assert!(itfm.len() == 8, "RFTEST M8 ITFM layout");
        itfm[3] |= 0x80;
        configure(&mut uart, &packet::<16>(6, 0x39, &itfm), 0x39, &mut framer).await;
        info!(
            "RFTEST profile ms={} verified=true power=full rate_ms=1000 nmea=false itfm=true",
            ms()
        );
    }
    UART_ERRORS.store(0, Relaxed);
    framer.reset();
    framer.rejected = 0;
    FRAME_ERRORS.store(0, Relaxed);
    info!(
        "RFTEST receiver ms={} generation={} baud={} profile=continuous_1hz_ram_only",
        ms(),
        if m10 { "M10" } else { "M8" },
        baud
    );
    READY.signal(());
    let (mut tx, mut rx) = uart.split();
    embassy_futures::join::join(receive(&mut rx, &mut framer), polling(&mut tx, m10)).await;
}

async fn polling(tx: &mut BufferedUartTx<'_>, m10: bool) {
    let mut ticks = 0u64;
    let mut prior = [0u32; 6];
    let mut pending = [false; 6];
    let mut next = Instant::now();
    // Five 200 ms slots per second; one satellite list every five seconds.
    loop {
        Timer::at(next).await;
        let slot = (ticks % 5) as usize;
        let job = match slot {
            0 => Some(if m10 { 0 } else { 2 }),
            1 => Some(if m10 { 1 } else { 3 }),
            2 => Some(4),
            3 if ticks / 5 % 5 == 0 => Some(5),
            // Probe SPAN on M8 as well: NAK/timeout is reported, never made up.
            4 if !m10 && ticks / 5 % 30 == 0 => Some(1),
            _ => None,
        };
        if let Some(i) = job {
            let (class, id, name) = JOBS[i];
            let seen = SEEN[i].load(Relaxed);
            if pending[i] {
                info!(
                    "RFTEST capability ms={} cycle={} mode={} name={} status={} count={}",
                    ms(),
                    CYCLE.load(Relaxed),
                    MODE.load(Relaxed),
                    name,
                    if NAK.load(Relaxed) & (1 << i) != 0 {
                        "nak"
                    } else if seen == prior[i] {
                        "timeout"
                    } else {
                        "ok"
                    },
                    seen
                );
            }
            if NAK.load(Relaxed) & (1 << i) == 0 {
                prior[i] = seen;
                pending[i] = true;
                if !matches!(
                    with_timeout(Duration::from_secs(1), tx.write_all(&poll(class, id))).await,
                    Ok(Ok(()))
                ) {
                    UART_ERRORS.fetch_add(1, Relaxed);
                }
            }
        }
        if slot == 4 {
            info!("RFTEST health ms={} cycle={} mode={} rx_bytes={} uart_errors={} frame_errors={} audio_errors={} queue_errors={} sd_blocks={}",ms(),CYCLE.load(Relaxed),MODE.load(Relaxed),RX_BYTES.load(Relaxed),UART_ERRORS.load(Relaxed),FRAME_ERRORS.load(Relaxed),crate::audio::ERRORS.load(Relaxed),crate::audio::QUEUE_ERRORS.load(Relaxed),caracal_evo::sd::WRITE_BLOCKS.load(Relaxed));
        }
        ticks += 1;
        next += Duration::from_millis(200);
        if Instant::now() > next + Duration::from_millis(200) {
            next = Instant::now();
        }
    }
}

async fn receive(rx: &mut BufferedUartRx<'_>, framer: &mut BoundedFramer<2048>) {
    let mut raw = [0u8; 128];
    let mut seq = 0u32;
    loop {
        match with_timeout(Duration::from_millis(500), rx.read(&mut raw)).await {
            Ok(Ok(n)) => {
                RX_BYTES.fetch_add(n as u32, Relaxed);
                for byte in &raw[..n] {
                    if let Some(Frame::Ubx {
                        class,
                        id,
                        payload: p,
                    }) = framer.push(*byte)
                    {
                        seq = seq.wrapping_add(1);
                        if let Some(i) = JOBS.iter().position(|(c, j, _)| *c == class && *j == id) {
                            SEEN[i].fetch_add(1, Relaxed);
                        }
                        log_frame(seq, class, id, p);
                    }
                }
                FRAME_ERRORS.store(framer.rejected, Relaxed);
            }
            Ok(Err(_)) => {
                UART_ERRORS.fetch_add(1, Relaxed);
                framer.reset();
                warn!(
                    "RFTEST uart_error ms={} cycle={} mode={}",
                    ms(),
                    CYCLE.load(Relaxed),
                    MODE.load(Relaxed)
                );
            }
            Err(_) => framer.reset(),
        }
    }
}

fn log_frame(seq: u32, class: u8, id: u8, p: &[u8]) {
    let now = ms();
    let mode = MODE.load(Relaxed);
    let cycle = CYCLE.load(Relaxed);
    match (class,id) {
        (10,0x38)=>if let Some(blocks)=rf_blocks(p) {
            for b in blocks {
                let r=Rf::decode(b).unwrap();
                info!("RFTEST rf ms={} cycle={} mode={} seq={} block={} flags={} jam_state={} ant_status={} ant_power={} post={} noise={} agc={} cw={} ofs_i={} mag_i={} ofs_q={} mag_q={}",
                    now,cycle,mode,seq,r.block,r.flags,r.flags&3,r.ant_status,r.ant_power,r.post,r.noise,r.agc,r.cw,r.ofs_i,r.mag_i,r.ofs_q,r.mag_q);
            }
        }else{malformed(now,class,id,p.len());},
        (10,0x31)=>if let Some(blocks)=span_blocks(p) {
            for (block,b) in blocks.enumerate() {
                info!("RFTEST span ms={} cycle={} mode={} seq={} block={} pga={} span_hz={} res_hz={} center_hz={}",now,cycle,mode,seq,block,b[268],u32_at(b,256),u32_at(b,260),u32_at(b,264));
                for (chunk,bytes) in b[..256].chunks_exact(64).enumerate() {
                    let mut hex=heapless::String::<128>::new();
                    for byte in bytes {write!(&mut hex,"{byte:02x}").unwrap();}
                    info!("RFTEST bins ms={} cycle={} mode={} seq={} block={} offset={} hex={}",now,cycle,mode,seq,block,chunk*64,hex.as_str());
                }
            }
        }else{malformed(now,class,id,p.len());},
        (10,9) if p.len()==60=>info!("RFTEST hw ms={} cycle={} mode={} seq={} block=0 noise={} agc={} cw={} jam_state={} ant_status={} ant_power={} flags={}",now,cycle,mode,seq,u16_at(p,16),u16_at(p,18),p[45],(p[22]>>2)&3,p[20],p[21],p[22]),
        (10,11) if p.len()==28=>info!("RFTEST hw2 ms={} cycle={} mode={} seq={} block=0 ofs_i={} mag_i={} ofs_q={} mag_q={} cfg_source={} low_cfg={} post={}",now,cycle,mode,seq,p[0] as i8,p[1],p[2] as i8,p[3],p[4],u32_at(p,8),u32_at(p,20)),
        (1,7)=>if let Some(nav)=nav_pvt(p) {
            info!("RFTEST nav ms={} cycle={} mode={} seq={} tow_ms={} fix={} flags={} valid={} sv={} hacc_mm={} pdop_centi={}",now,cycle,mode,seq,nav.tow_ms,nav.fix_type,nav.flags,nav.valid,nav.satellites,nav.horizontal_accuracy_mm,nav.position_dop_centi);
        }else{malformed(now,class,id,p.len());},
        (1,0x35)=>if let Some(blocks)=sat_blocks(p) {
            for b in blocks {
                info!("RFTEST sat ms={} cycle={} mode={} seq={} tow_ms={} gnss={} sv={} cno={} elev={} azim={} residual_dm={} flags={}",now,cycle,mode,seq,u32_at(p,0),b[0],b[1],b[2],b[3] as i8,u16_at(b,4) as i16,u16_at(b,6) as i16,u32_at(b,8));
            }
        }else{malformed(now,class,id,p.len());},
        (5,ack) if p.len()==2=> {
            info!("RFTEST ack ms={} cycle={} mode={} class={} id={} ack={}",now,cycle,mode,p[0],p[1],ack);
            if ack==0 {if let Some(i)=JOBS.iter().position(|(c,j,_)|*c==p[0]&&*j==p[1]) {NAK.fetch_or(1<<i,Relaxed);}}
        },
        _=> {
            // Preserve unknown/extended monitor and configuration replies for offline decoding.
            for (chunk,bytes) in p.chunks(64).enumerate() {
                let mut hex=heapless::String::<128>::new();for b in bytes {write!(hex,"{b:02x}").unwrap();}
                info!("RFTEST raw ms={} cycle={} mode={} seq={} class={} id={} length={} offset={} hex={}",now,cycle,mode,seq,class,id,p.len(),chunk*64,hex.as_str());
            }
        }
    }
}
fn malformed(now: u64, class: u8, id: u8, len: usize) {
    warn!(
        "RFTEST malformed ms={} cycle={} mode={} class={} id={} length={}",
        now,
        CYCLE.load(Relaxed),
        MODE.load(Relaxed),
        class,
        id,
        len
    );
}
