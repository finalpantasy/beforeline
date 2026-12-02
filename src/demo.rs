use anyhow::Result;
use beforeline::Vault;
use std::{fs, path::Path};
use tempfile::TempDir;

pub fn create() -> Result<(TempDir, Vault)> {
    let workspace = tempfile::tempdir()?;
    let root = workspace.path().join("Field Station Archive");
    fs::create_dir(&root)?;
    let vault = Vault::create(&workspace.path().join("Demo Vault"), &root)?;

    put(
        &root,
        "README.md",
        "# Field station archive\n\nObservations from the North Basin monitoring station.\n",
    )?;
    put(
        &root,
        "Logs/2025/May observations.md",
        "# May observations\n\nKeep original entries in collection order.\n\n- 01 May | 11.4 °C | Calm\n- 02 May | 12.1 °C | Light rain\n- 03 May | 10.8 °C | Wind NW\n",
    )?;
    put(
        &root,
        "Logs/2025/April observations.md",
        "# April observations\n\n- 28 Apr | 8.2 °C | Overcast\n- 29 Apr | 9.9 °C | Clear\n",
    )?;
    put(
        &root,
        "Notes/Calibration.md",
        "# Calibration\n\nThe north sensor was calibrated against the bench sample.\nOffset: +0.6 °C.\n",
    )?;
    put(
        &root,
        "Notes/Specimen labels.md",
        "# Specimen labels\n\nNB-08: shallow channel\nNB-09: south ledge\nNB-10: creek mouth\n",
    )?;
    put(
        &root,
        "Notes/Field protocol.md",
        "# Field protocol\n\nRead both gauges before taking a temperature. Preserve any handwritten corrections.\n",
    )?;
    put(
        &root,
        "Data/Cross sections.csv",
        "section,latitude,depth_m\nA,46.9521,4.25\nB,46.9571,9.72\nC,46.9622,7.80\n",
    )?;
    put(
        &root,
        "Data/May water levels.csv",
        "time_utc,station,level_m\n00:00,north,2.43\n06:00,north,2.01\n12:00,north,2.51\n",
    )?;
    put(
        &root,
        "Data/Sonde readings.bin",
        (0..50_000u32)
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>(),
    )?;
    fs::create_dir_all(root.join("Field inbox/Ready for review"))?;
    vault.checkpoint("Archive imported", true)?;

    put(
        &root,
        "Inventory.csv",
        "path,record type\nLogs/,observation\nData/,instrument\nNotes/,field notes\n",
    )?;
    put(
        &root,
        "Data/Weather summary.csv",
        "month,cloud_cover_pct,mean_temp_c\nApril,48,9.7\nMay,64,11.3\n",
    )?;
    vault.checkpoint("Inventory checked", true)?;

    put(
        &root,
        "Maps/Survey keys.txt",
        "N1 North bank\nN2 Creek mouth\nS1 South ledge\n",
    )?;
    put(
        &root,
        "Reports/Monthly summary.md",
        "# May summary\n\nTemperatures were stable after the bench calibration. Keep the manual entries for comparison.\n",
    )?;
    put(
        &root,
        "Reports/Árbol transect.md",
        "# Árbol transect\n\nRechecked the position of the third monument. No marker moved.\n",
    )?;
    vault.checkpoint("Field records cataloged", true)?;
    vault.checkpoint("Before bulk rename", true)?;

    fs::create_dir_all(root.join("Sync/2025"))?;
    fs::rename(
        root.join("Logs/2025/April observations.md"),
        root.join("Sync/2025/April observations.md"),
    )?;
    fs::rename(
        root.join("Reports/Árbol transect.md"),
        root.join("Sync/2025/Árbol transect.md"),
    )?;
    fs::remove_file(root.join("Notes/Specimen labels.md"))?;
    fs::remove_file(root.join("Data/May water levels.csv"))?;
    put(
        &root,
        "Logs/2025/May observations.md",
        "# May observations\n\nReplaced automatically from the sync cache.\n\n- 01 May | 11.4 °C | Calm\n- 02 May | 0.0 °C | Missing reading\n- 03 May | 10.8 °C | Wind NW\n",
    )?;
    put(
        &root,
        "Notes/Calibration.md",
        "# Calibration\n\nNorth sensor calibration reset by sync.\nOffset: 0.0 °C.\n",
    )?;
    put(
        &root,
        "Reports/Monthly summary.md",
        "# May summary\n\nThis local copy was replaced with a draft.\n",
    )?;
    put(
        &root,
        "Sync/conflicts.txt",
        "3 older copies replaced local files.\n2 expected inputs were absent from the cache.\n",
    )?;
    put(
        &root,
        "Sync/operation.json",
        "{\"operation\":\"bulk rename\",\"status\":\"interrupted\"}\n",
    )?;
    vault.checkpoint("Interrupted archive sync", true)?;

    Ok((workspace, vault))
}

fn put(root: &Path, relative: &str, contents: impl AsRef<[u8]>) -> Result<()> {
    let target = root.join(relative);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(target, contents)?;
    Ok(())
}
