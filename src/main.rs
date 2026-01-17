use bluer::{
    AdapterEvent, DeviceEvent, DeviceProperty, DiscoveryFilter, DiscoveryTransport, Session,
};
use futures::{StreamExt, stream::SelectAll};
use std::collections::HashSet;
use uuid::Uuid;

const TARGET_MACS: &[&str] = &[
    "dc:b0:43:65:14:c6", // 書斎
    "e9:57:66:3e:87:8e", // 寝室
    "d8:b9:5e:42:cb:aa", // リビング
];

const METER_SERVICE_UUID: Uuid = Uuid::from_u128(0x0000_fd3d_0000_1000_8000_0080_5f9b_34fb);

#[derive(Debug)]
struct SwitchBotMeter {
    battery: u8,
    temperature_c: f32,
    humidity: u8,

    is_encrypted: bool,
    is_dual_state_mode: bool,
    is_status_off: bool,
    is_temperature_high_alert: bool,
    is_temperature_low_alert: bool,
    is_humidity_high_alert: bool,
    is_humidity_low_alert: bool,
    is_temperature_unit_f: bool,
}

impl SwitchBotMeter {
    /// Qiita 記事の 6 オクテット Service Data を Rust で再実装
    fn from_service_data(data: &[u8]) -> Option<Self> {
        if data.len() < 6 {
            return None;
        }

        let b0 = data[0];
        let b1 = data[1];
        let b2 = data[2];
        let b3 = data[3];
        let b4 = data[4];
        let b5 = data[5];

        let is_encrypted = (b0 & 0b1000_0000) != 0;

        let is_dual_state_mode = (b1 & 0b1000_0000) != 0;
        let is_status_off = (b1 & 0b0100_0000) != 0;

        let battery = b2 & 0b0111_1111;

        let is_temperature_high_alert = (b3 & 0b1000_0000) != 0;
        let is_temperature_low_alert = (b3 & 0b0100_0000) != 0;
        let is_humidity_high_alert = (b3 & 0b0010_0000) != 0;
        let is_humidity_low_alert = (b3 & 0b0001_0000) != 0;

        // 低位 4bit が 0.1℃刻みの小数部
        let fractional = (b3 & 0b0000_1111) as f32 / 10.0;

        let is_temperature_above_freezing = (b4 & 0b1000_0000) != 0;
        let integer = (b4 & 0b0111_1111) as f32;

        let mut temperature_c = integer + fractional;
        if !is_temperature_above_freezing {
            temperature_c = -temperature_c;
        }

        let is_temperature_unit_f = (b5 & 0b1000_0000) != 0;
        let humidity = b5 & 0b0111_1111;

        Some(SwitchBotMeter {
            battery,
            temperature_c,
            humidity,

            is_encrypted,
            is_dual_state_mode,
            is_status_off,
            is_temperature_high_alert,
            is_temperature_low_alert,
            is_humidity_high_alert,
            is_humidity_low_alert,
            is_temperature_unit_f,
        })
    }

    fn print(&self) {
        println!("----");
        println!("battery: {}", self.battery);
        println!("temperature: {:.1}", self.temperature_c);
        println!("humidity: {}", self.humidity);
        println!();
        println!("isEncrypted: {}", self.is_encrypted);
        println!("isDualStateMode: {}", self.is_dual_state_mode);
        println!("isStatusOff: {}", self.is_status_off);
        println!("isTemperatureHighAlert: {}", self.is_temperature_high_alert);
        println!("isTemperatureLowAlert: {}", self.is_temperature_low_alert);
        println!("isHumidityHighAlert: {}", self.is_humidity_high_alert);
        println!("isHumidityLowAlert: {}", self.is_humidity_low_alert);
        println!("isTemperatureUnitF: {}", self.is_temperature_unit_f);
        println!("----");
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> bluer::Result<()> {
    env_logger::init();

    let session = Session::new().await?;
    let adapter = session.default_adapter().await?;
    adapter.set_powered(true).await?;

    println!(
        "Using adapter {} ({})",
        adapter.name(),
        adapter.address().await?
    );

    // ---- BlueZ の discovery フィルタを設定 (LE 専用 & duplicate_data を有効化) ----
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            duplicate_data: true, // 同じデバイスからの広告も毎回通知してもらう
            // rssi / pathloss は特に制限しない
            ..Default::default()
        })
        .await?;

    // MAC アドレスのフィルタセット（全部小文字で持つ）
    let target_macs: HashSet<String> = TARGET_MACS.iter().map(|s| s.to_ascii_lowercase()).collect();

    // デバイス発見用のストリーム
    let device_events = adapter.discover_devices().await?;
    futures::pin_mut!(device_events);

    // 個々の Device の PropertyChanged をまとめるストリーム
    let mut change_events: SelectAll<_> = SelectAll::new();

    loop {
        tokio::select! {
            // 1) 新しいデバイスが見つかったとき
            Some(evt) = device_events.next() => {
                let AdapterEvent::DeviceAdded(addr) = evt else {
                    continue
                };

                let device = adapter.device(addr)?;

                // MAC アドレスでフィルタ
                let addr_str = device.address().to_string().to_ascii_lowercase();

                if !target_macs.contains(&addr_str) {
                    continue;
                }

                println!("Found target device: {}", addr_str);

                // このデバイスの PropertyChanged ストリームを登録
                let dev_events = device
                    .events()
                    .await?
                    .map(move |ev| (addr, ev)); // addr を一緒に流す

                change_events.push(dev_events);
            }

            // 2) どれかのデバイスで PropertyChanged が起きたとき
            Some((addr, DeviceEvent::PropertyChanged(prop))) = change_events.next() => {
                let DeviceProperty::ServiceData(service_data_map) = prop else {
                    continue;
                };

                let Some(raw) = service_data_map.get(&METER_SERVICE_UUID) else {
                    continue;
                };

                let Some(meter) = SwitchBotMeter::from_service_data(raw) else {
                    continue;
                };

                // どのデバイスから来たかも分かるように表示
                let device = adapter.device(addr)?;
                let addr_str = device.address().to_string();

                println!("Device: {}", addr_str);
                meter.print();
            }

            else => {
                // どちらのストリームも終わったら終了
                break;
            }
        }
    }

    Ok(())
}
