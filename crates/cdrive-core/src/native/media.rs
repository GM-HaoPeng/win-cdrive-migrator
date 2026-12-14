//! Display-only media hints. Never persisted in migration contracts or used as identity.
use super::{DeviceIoControl, Volume};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaType {
    Ssd,
    Hdd,
    Mixed,
    Unknown,
}
impl MediaType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssd => "SSD",
            Self::Hdd => "HDD",
            Self::Mixed => "混合介质",
            Self::Unknown => "介质未知",
        }
    }
}
#[derive(Clone, Debug)]
pub struct VolumeMedia {
    pub volume: Volume,
    pub media: MediaType,
}

const MAX_EXTENTS: usize = 128;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x00560000;
const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d1400;
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Extent {
    disk: u32,
    offset: i64,
    length: i64,
}
#[repr(C)]
struct Extents {
    count: u32,
    extents: [Extent; MAX_EXTENTS],
}
#[repr(C)]
struct Query {
    property: u32,
    kind: u32,
    extra: [u8; 4],
}
#[repr(C)]
#[derive(Default)]
struct Seek {
    version: u32,
    size: u32,
    penalty: u8,
    padding: [u8; 3],
}

fn extent_disks(output: &Extents, returned: u32) -> Option<Vec<u32>> {
    let count = output.count as usize;
    if count == 0 || count > MAX_EXTENTS || (returned as usize) < 8 + count * size_of::<Extent>() {
        return None;
    }
    let mut disks = output.extents[..count]
        .iter()
        .map(|e| e.disk)
        .collect::<Vec<_>>();
    disks.sort_unstable();
    disks.dedup();
    Some(disks)
}
fn decode_seek(value: &Seek, returned: u32) -> MediaType {
    if returned < size_of::<Seek>() as u32
        || value.version < size_of::<Seek>() as u32
        || value.size < size_of::<Seek>() as u32
    {
        return MediaType::Unknown;
    }
    match value.penalty {
        0 => MediaType::Ssd,
        1 => MediaType::Hdd,
        _ => MediaType::Unknown,
    }
}
fn merge(values: impl IntoIterator<Item = MediaType>) -> MediaType {
    let mut result = None;
    for value in values {
        if value == MediaType::Unknown {
            return value;
        }
        result = Some(match result {
            None => value,
            Some(previous) if previous == value => value,
            _ => MediaType::Mixed,
        });
    }
    result.unwrap_or(MediaType::Unknown)
}
fn disk_media(disk: u32) -> MediaType {
    let Ok(file) = OpenOptions::new()
        .access_mode(0)
        .share_mode(3)
        .open(format!("\\\\.\\PhysicalDrive{disk}"))
    else {
        return MediaType::Unknown;
    };
    let query = Query {
        property: 7,
        kind: 0,
        extra: [0; 4],
    }; // StorageDeviceSeekPenaltyProperty / PropertyStandardQuery.
    let mut value = Seek::default();
    let mut returned = 0;
    // Fixed-size, initialized buffers; read-only IOCTL; File owns the device handle.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&query as *const Query).cast(),
            size_of::<Query>() as u32,
            (&mut value as *mut Seek).cast(),
            size_of::<Seek>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        MediaType::Unknown
    } else {
        decode_seek(&value, returned)
    }
}
fn volume_media(volume: &Volume, cache: &mut HashMap<u32, MediaType>) -> MediaType {
    let Ok(file) = OpenOptions::new()
        .access_mode(0)
        .share_mode(3)
        .open(volume.guid.trim_end_matches('\\'))
    else {
        return MediaType::Unknown;
    };
    let mut output = Extents {
        count: 0,
        extents: [Extent::default(); MAX_EXTENTS],
    };
    let mut returned = 0;
    // Bound unusually large/spanned devices: unsupported or truncated replies are unknown.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            std::ptr::null(),
            0,
            (&mut output as *mut Extents).cast(),
            size_of::<Extents>() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return MediaType::Unknown;
    }
    let Some(disks) = extent_disks(&output, returned) else {
        return MediaType::Unknown;
    };
    merge(
        disks
            .into_iter()
            .map(|disk| *cache.entry(disk).or_insert_with(|| disk_media(disk))),
    )
}
/// Called by the desktop refresh worker; physical disks shared by volumes are queried once.
pub fn volumes() -> Vec<crate::Result<VolumeMedia>> {
    let mut cache = HashMap::new();
    super::volumes()
        .into_iter()
        .map(|result| {
            result.map(|volume| {
                let media = if volume.fixed
                    && volume.filesystem == "NTFS"
                    && !volume.root.eq_ignore_ascii_case("C:\\")
                {
                    volume_media(&volume, &mut cache)
                } else {
                    MediaType::Unknown
                };
                VolumeMedia { volume, media }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_or_invalid_driver_replies_are_unknown() {
        assert_eq!(size_of::<Extent>(), 24);
        assert_eq!(size_of::<Seek>(), 12);
        let mut extents = Extents {
            count: 1,
            extents: [Extent::default(); MAX_EXTENTS],
        };
        extents.extents[0].disk = 4;
        assert_eq!(extent_disks(&extents, 32), Some(vec![4]));
        assert_eq!(extent_disks(&extents, 31), None);
        extents.count = 129;
        assert_eq!(extent_disks(&extents, u32::MAX), None);
        extents.count = 0;
        assert_eq!(extent_disks(&extents, 0), None);
        let mut descriptor = Seek {
            version: 12,
            size: 12,
            penalty: 0,
            padding: [0; 3],
        };
        assert_eq!(decode_seek(&descriptor, 12), MediaType::Ssd);
        descriptor.penalty = 1;
        assert_eq!(decode_seek(&descriptor, 12), MediaType::Hdd);
        descriptor.penalty = 2;
        assert_eq!(decode_seek(&descriptor, 12), MediaType::Unknown);
        descriptor.penalty = 0;
        assert_eq!(decode_seek(&descriptor, 8), MediaType::Unknown);
        descriptor.version = 0;
        assert_eq!(decode_seek(&descriptor, 12), MediaType::Unknown);
    }
    #[test]
    fn spanned_volume_requires_all_underlying_disks_to_agree() {
        assert_eq!(merge([]), MediaType::Unknown);
        assert_eq!(merge([MediaType::Ssd, MediaType::Ssd]), MediaType::Ssd);
        assert_eq!(merge([MediaType::Hdd, MediaType::Hdd]), MediaType::Hdd);
        assert_eq!(merge([MediaType::Ssd, MediaType::Hdd]), MediaType::Mixed);
        assert_eq!(
            merge([MediaType::Ssd, MediaType::Unknown]),
            MediaType::Unknown
        );
    }
}
