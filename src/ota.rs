use embassy_net::tcp::TcpSocket;
use esp_bootloader_esp_idf::{
    ota::OtaImageState,
    ota_updater::OtaUpdater,
    partitions::{PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table},
};
use esp_storage::FlashStorage;

const SECTOR: usize = FlashStorage::SECTOR_SIZE as usize;
const DIGEST: usize = 32;

pub async fn upload(
    flash: &mut FlashStorage<'_>,
    socket: &mut TcpSocket<'_>,
    length: usize,
    mut buffered: &[u8],
) -> Result<(), &'static str> {
    if length < SECTOR || length % 4 != 0 || buffered.len() > length {
        return Err("invalid image length");
    }

    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let booted = read_partition_table(flash, &mut table)
        .and_then(|table| table.booted_partition())
        .map_err(|_| "cannot identify booted slot")?
        .ok_or("cannot identify booted slot")?;
    let mut updater = OtaUpdater::new(flash, &mut table).map_err(|_| "no OTA slots")?;
    let (mut slot, target) = updater.next_partition().map_err(|_| "no inactive slot")?;
    let target_type = PartitionType::App(target);
    if booted.partition_type() == target_type || length > slot.capacity() {
        return Err("image does not fit an inactive slot");
    }

    esp_println::println!("OTA: receiving {length} bytes for {target:?}");
    let mut sector = [0; SECTOR];
    let mut expected = [0; DIGEST];
    for offset in (0..length).step_by(SECTOR) {
        let count = (length - offset).min(SECTOR);
        let copied = buffered.len().min(count);
        sector[..copied].copy_from_slice(&buffered[..copied]);
        buffered = &buffered[copied..];
        let mut received = copied;
        while received < count {
            let n = match socket.read(&mut sector[received..count]).await {
                Ok(n) if n > 0 => n,
                result => {
                    esp_println::println!(
                        "OTA: read stopped at {}/{} bytes: {result:?}",
                        offset + received,
                        length,
                    );
                    return Err("upload interrupted");
                }
            };
            received += n;
        }

        if offset == 0 && (sector[0] != 0xe9 || sector[12..14] != [0, 0] || sector[23] != 1) {
            return Err("expected an ESP32 app image with a digest");
        }
        if offset + count > length - DIGEST {
            let start = (length - DIGEST).saturating_sub(offset);
            let digest_offset = (offset + start) - (length - DIGEST);
            expected[digest_offset..digest_offset + count - start]
                .copy_from_slice(&sector[start..count]);
        }
        slot.write(offset as u32, &sector[..count]).map_err(|err| {
            esp_println::println!("OTA slot {target:?} at {offset:#x}: {err:?}");
            "flash write failed"
        })?;
    }

    esp_println::println!("OTA: verifying {target:?}");
    let entry = read_partition_table(flash, &mut table)
        .and_then(|table| table.find_partition(target_type))
        .map_err(|_| "cannot locate written slot")?
        .ok_or("cannot locate written slot")?;
    if entry.sha256(flash).map_err(|_| "invalid image on flash")? != expected {
        return Err("image digest mismatch");
    }

    let mut updater = OtaUpdater::new(flash, &mut table).map_err(|_| "no OTA slots")?;
    updater
        .ota_data()
        .and_then(|mut ota| {
            ota.set_current_app_partition(target)?;
            ota.set_current_ota_state(OtaImageState::Undefined)
        })
        .map_err(|_| "could not select new slot")
}

pub fn confirm_boot(flash: &mut FlashStorage<'_>) -> Result<u32, &'static str> {
    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let partition = read_partition_table(flash, &mut table)
        .and_then(|table| table.booted_partition())
        .map_err(|_| "cannot identify booted slot")?
        .ok_or("cannot identify booted slot")?;
    let mut updater = OtaUpdater::new(flash, &mut table).map_err(|_| "no OTA slots")?;
    let mut ota = updater.ota_data().map_err(|_| "no OTA metadata")?;
    let selected = ota
        .current_app_partition()
        .map_err(|_| "invalid OTA selection")?;
    if partition.partition_type() == PartitionType::App(selected)
        && ota.current_ota_state().ok() == Some(OtaImageState::PendingVerify)
    {
        ota.set_current_ota_state(OtaImageState::Valid)
            .map_err(|_| "could not confirm boot")?;
    }
    Ok(partition.offset())
}
