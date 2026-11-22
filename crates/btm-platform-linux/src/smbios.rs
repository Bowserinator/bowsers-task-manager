//! Memory module details from the SMBIOS structure table.

use smbioslib::{MemoryFormFactor, MemorySize, MemorySizeExtended, MemorySpeed, SMBiosData, SMBiosMemoryDevice};

const END_OF_TABLE: u8 = 127;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryModule {
    pub size_mb: u64,
    pub speed_mts: Option<u32>,
    pub form_factor: Option<&'static str>,
}

impl MemoryModule {
    pub fn populated(&self) -> bool {
        self.size_mb > 0
    }
}

fn module(device: SMBiosMemoryDevice<'_>) -> MemoryModule {
    let size_mb = match device.size() {
        Some(MemorySize::Megabytes(mb)) => u64::from(mb),
        Some(MemorySize::Kilobytes(kb)) => u64::from(kb) / 1024,
        Some(MemorySize::SeeExtendedSize) => match device.extended_size() {
            Some(MemorySizeExtended::Megabytes(mb)) => u64::from(mb),
            _ => 0,
        },
        _ => 0,
    };
    let form_factor = device.form_factor().and_then(|form| {
        Some(match form.value {
            MemoryFormFactor::Simm => "SIMM",
            MemoryFormFactor::Dimm => "DIMM",
            MemoryFormFactor::Rimm => "RIMM",
            MemoryFormFactor::Sodimm => "SODIMM",
            MemoryFormFactor::Fbdimm => "FB-DIMM",
            MemoryFormFactor::Die => "Die",
            _ => return None,
        })
    });
    let speed_mts = [device.configured_memory_speed(), device.speed()].into_iter().flatten().find_map(|speed| {
        match speed {
            MemorySpeed::MTs(mts) => Some(u32::from(mts)),
            _ => None,
        }
    });
    MemoryModule { size_mb, speed_mts, form_factor }
}

/// Every complete memory slot described by the table, populated or not.
pub fn parse_memory_modules(table: &[u8]) -> Vec<MemoryModule> {
    SMBiosData::from_vec_and_version(table.to_vec(), None)
        .iter()
        .take_while(|entry| entry.header.struct_type() != END_OF_TABLE)
        .filter_map(|entry| entry.as_type())
        .map(module)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use smbioslib::SMBiosStruct;

    fn device(size: u16, form: u8, speed: u16, configured: u16) -> Vec<u8> {
        let mut s = vec![0u8; 0x22];
        s[0] = SMBiosMemoryDevice::STRUCT_TYPE;
        s[1] = 0x22;
        s[0x0C..0x0E].copy_from_slice(&size.to_le_bytes());
        s[0x0E] = form;
        s[0x15..0x17].copy_from_slice(&speed.to_le_bytes());
        s[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        s.extend_from_slice(b"DIMM A\0\0");
        s
    }

    #[test]
    fn parses_populated_and_empty_slots() {
        let mut table = device(16384, 0x09, 3200, 2933);
        table.extend(device(0, 0x09, 0, 0));
        table.extend([END_OF_TABLE, 4, 0, 0, 0, 0]);
        table.extend(device(8192, 0x09, 1, 1));
        let m = parse_memory_modules(&table);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0], MemoryModule { size_mb: 16384, speed_mts: Some(2933), form_factor: Some("DIMM") });
        assert!(!m[1].populated());
    }

    #[test]
    fn damaged_tables_do_not_panic() {
        let table = device(4096, 0x0D, 2400, 0);
        for cut in 0..table.len() {
            let _ = parse_memory_modules(&table[..cut]);
        }
        assert_eq!(parse_memory_modules(&table)[0].speed_mts, Some(2400));
        assert!(parse_memory_modules(&[1, 2, 3]).is_empty());
    }
}
