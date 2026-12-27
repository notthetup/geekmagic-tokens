use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, mutex::Mutex};
use embedded_storage::nor_flash::{ErrorType, NorFlash, ReadNorFlash};
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_nvs::{Nvs, error::Error, platform::Crc};
use esp_storage::{FlashStorage, FlashStorageError};

pub type Shared = Mutex<CriticalSectionRawMutex, FlashStorage<'static>>;

pub struct Platform<'a, 'd>(&'a mut FlashStorage<'d>);

impl Crc for Platform<'_, '_> {
    fn crc32(init: u32, data: &[u8]) -> u32 {
        esp_hal::rom::crc::crc32_le(init, data)
    }
}

impl ErrorType for Platform<'_, '_> {
    type Error = FlashStorageError;
}

impl ReadNorFlash for Platform<'_, '_> {
    const READ_SIZE: usize = <FlashStorage<'static> as ReadNorFlash>::READ_SIZE;
    fn read(&mut self, offset: u32, bytes: &mut [u8]) -> Result<(), Self::Error> {
        ReadNorFlash::read(self.0, offset, bytes)
    }
    fn capacity(&self) -> usize {
        ReadNorFlash::capacity(self.0)
    }
}

impl NorFlash for Platform<'_, '_> {
    const WRITE_SIZE: usize = <FlashStorage<'static> as NorFlash>::WRITE_SIZE;
    const ERASE_SIZE: usize = <FlashStorage<'static> as NorFlash>::ERASE_SIZE;
    fn write(&mut self, offset: u32, bytes: &[u8]) -> Result<(), Self::Error> {
        NorFlash::write(self.0, offset, bytes)
    }
    fn erase(&mut self, from: u32, to: u32) -> Result<(), Self::Error> {
        NorFlash::erase(self.0, from, to)
    }
}

pub fn open<'a, 'd>(flash: &'a mut FlashStorage<'d>) -> Result<Nvs<Platform<'a, 'd>>, Error> {
    let mut buffer = [0; PARTITION_TABLE_MAX_LEN];
    let partition = read_partition_table(flash, &mut buffer)
        .and_then(|table| table.find_partition(PartitionType::Data(DataPartitionSubType::Nvs)))
        .map_err(|_| Error::FlashError)?
        .filter(|p| p.label_as_str() == "nvs" && !p.is_encrypted() && !p.is_read_only())
        .ok_or(Error::FlashError)?;
    Nvs::new(
        partition.offset() as usize,
        partition.len() as usize,
        Platform(flash),
    )
}

use alloc::{string::String, vec::Vec};
use esp_nvs::{Get, Key};
use serde::{Deserialize, Serialize};

const CODEX: Key = Key::from_array(b"codex");
const CLAUDE: Key = Key::from_array(b"claude");
const ACCOUNT: Key = Key::from_array(b"account");
const REFRESH: Key = Key::from_array(b"refresh");
const ACCESS: Key = Key::from_array(b"access");
const CREDENTIALS: Key = Key::from_array(b"credentials");

#[derive(Deserialize, Serialize, PartialEq)]
pub struct CodexAuth {
    pub refresh_token: String,
    pub account_id: String,
}

#[derive(Deserialize)]
struct CodexFile {
    tokens: CodexAuth,
}

#[derive(Deserialize)]
struct ClaudeFile {
    access_token: String,
}

pub fn load_codex(flash: &mut FlashStorage<'_>) -> Result<CodexAuth, Error> {
    read_codex(&mut open(flash)?)
}

fn read_codex(nvs: &mut Nvs<impl esp_nvs::platform::Platform>) -> Result<CodexAuth, Error> {
    match Get::<Vec<u8>>::get(nvs, &CODEX, &CREDENTIALS) {
        Ok(json) => serde_json::from_slice(&json).map_err(|_| Error::CorruptedData),
        Err(Error::NamespaceNotFound | Error::KeyNotFound) => Ok(CodexAuth {
            account_id: nvs.get(&CODEX, &ACCOUNT)?,
            refresh_token: nvs.get(&CODEX, &REFRESH)?,
        }),
        Err(err) => Err(err),
    }
}

pub fn load_claude(flash: &mut FlashStorage<'_>) -> Result<String, Error> {
    open(flash)?.get(&CLAUDE, &ACCESS)
}

pub fn save_codex(flash: &mut FlashStorage<'_>, auth: &CodexAuth) -> Result<(), Error> {
    write_codex(&mut open(flash)?, auth)
}

fn write_codex(
    nvs: &mut Nvs<impl esp_nvs::platform::Platform>,
    auth: &CodexAuth,
) -> Result<(), Error> {
    let json = serde_json::to_vec(auth).map_err(|_| Error::CorruptedData)?;
    nvs.set(&CODEX, &CREDENTIALS, json.as_slice())
}

pub fn provision(
    flash: &mut FlashStorage<'_>,
    claude: bool,
    json: &[u8],
) -> Result<(), &'static str> {
    if claude {
        let file: ClaudeFile =
            serde_json::from_slice(json).map_err(|_| "invalid Claude auth JSON")?;
        if !valid_value(&file.access_token, 2048) {
            return Err("invalid Claude token");
        }
        open(flash)
            .and_then(|mut nvs| nvs.set(&CLAUDE, &ACCESS, file.access_token.as_str()))
            .map_err(|_| "could not save Claude token")
    } else {
        let file: CodexFile =
            serde_json::from_slice(json).map_err(|_| "invalid Codex auth JSON")?;
        if !valid_value(&file.tokens.account_id, 128)
            || !valid_value(&file.tokens.refresh_token, 3072)
        {
            return Err("invalid Codex credentials");
        }
        save_codex(flash, &file.tokens).map_err(|_| "could not save Codex credentials")
    }
}

fn valid_value(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|byte| byte.is_ascii_graphic())
}
