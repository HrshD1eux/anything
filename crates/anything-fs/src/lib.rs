pub mod mft;
#[cfg(windows)]
pub mod usn;
#[cfg(windows)]
pub mod volume;
pub mod walk;

#[derive(Debug, Clone)]
pub struct ScanStats {
    pub volume: String,
    pub entries: usize,
    pub elapsed_ms: u128,
    pub used_raw_mft: bool,
}

#[cfg(windows)]
pub use volume::{
    enumerate_ntfs_volumes, index_ntfs_volume, index_ntfs_volumes_parallel, is_elevated,
    rescan_ntfs_volume, NtfsVolumeHandle,
};

#[cfg(not(windows))]
#[derive(Debug, Clone)]
pub struct NtfsVolumeHandle {
    pub letter: char,
    pub root_label: String,
    pub device_path: String,
    pub serial: u32,
}

#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

#[cfg(not(windows))]
pub fn enumerate_ntfs_volumes() -> Vec<NtfsVolumeHandle> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn index_ntfs_volume(
    _index: &mut anything_core::SearchIndex,
    _vol: &NtfsVolumeHandle,
) -> anyhow::Result<ScanStats> {
    anyhow::bail!("raw NTFS MFT scanning is only supported on Windows")
}

#[cfg(not(windows))]
pub fn index_ntfs_volumes_parallel(
    _vols: &[NtfsVolumeHandle],
) -> (
    anything_core::SearchIndex,
    Vec<(String, anyhow::Result<ScanStats>)>,
) {
    (anything_core::SearchIndex::with_capacity(0), Vec::new())
}

#[cfg(not(windows))]
pub fn rescan_ntfs_volume(
    _index: &mut anything_core::SearchIndex,
    _vol: &NtfsVolumeHandle,
    _old_volume_id: u16,
) -> anyhow::Result<ScanStats> {
    anyhow::bail!("raw NTFS MFT scanning is only supported on Windows")
}

pub use walk::{
    enumerate_non_ntfs_fixed_roots, index_directory_walk, index_directory_walk_with_id,
    spawn_directory_watcher,
};
