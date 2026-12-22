//! Requested camera settings placed in the user-profile journal of a NOR image.
//!
//! An application-profile plan supplies the camera's NOR. A record that
//! already holds sealed copies keeps every byte except the requested ones:
//! each sealed copy takes the encoded values and is sealed again, so the
//! firmware reads them whichever copy it trusts. A record with no copy yet
//! takes the record `fujimod_settings::build` makes from the update's defaults.
use fujimod_catalog_resolution::ResolvedConfiguration;
use serde_json::{Value, json};
use sha2::Digest;
use std::collections::BTreeMap;

/// A NOR array's region unit, which `ProfileRecord::block` counts.
const NOR_UNIT: u64 = 0x1_0000;

/// Place `requested` in the journal records of `nor`. Returns what changed, per record.
pub(crate) fn place(
    resolved: &ResolvedConfiguration,
    nor: &mut [u8],
    requested: &BTreeMap<String, String>,
) -> Result<Value, String> {
    let layout = resolved
        .reference
        .settings
        .as_ref()
        .ok_or("selected firmware has no settings layout")?;
    let built = fujimod_settings::build(layout, nor, requested, None)?;
    let profile = layout
        .profile
        .as_ref()
        .ok_or_else(|| format!("{} has no user profile", layout.firmware_id))?;
    let built = built
        .profile
        .ok_or("the settings layout built no user profile")?;
    let mut changes: BTreeMap<&str, Vec<(u64, Vec<u8>)>> = BTreeMap::new();
    for (name, value) in requested {
        let setting = layout
            .settings
            .get(name)
            .ok_or_else(|| format!("unknown camera setting {name}"))?;
        if !profile.records.contains_key(&setting.store) {
            return Err(format!(
                "camera setting {name} is stored in the {}, which an application-profile run does not place",
                setting.store
            ));
        }
        let value = setting
            .values
            .get(value)
            .ok_or_else(|| format!("camera setting {name} has no value {value}"))?;
        changes
            .entry(&setting.store)
            .or_default()
            .push((setting.offset, value.clone()));
    }
    let mut placed = Vec::new();
    for (store, bytes) in changes {
        let record = &profile.records[store];
        let fresh = built
            .records
            .iter()
            .find(|candidate| candidate.block == record.block)
            .ok_or("the settings layout built no record for a requested store")?;
        let geometry = Journal {
            block: record.block,
            size: record.bytes,
            parity: record.parity_offset,
        };
        placed.push(place_record(store, &geometry, &fresh.bytes, &bytes, nor)?);
    }
    Ok(Value::Array(placed))
}

/// Place complete stock profile records in a fresh update and return the header for the board.
pub(crate) fn place_catalog_profile(
    resolved: &ResolvedConfiguration,
    nor: &mut Vec<u8>,
    requested: &BTreeMap<String, String>,
) -> Result<(Value, Vec<u8>), String> {
    let layout = resolved
        .reference
        .settings
        .as_ref()
        .ok_or("selected firmware has no settings layout")?;
    let profile = layout
        .profile
        .as_ref()
        .ok_or("firmware has no user profile")?;
    for name in requested.keys() {
        let setting = layout
            .settings
            .get(name)
            .ok_or_else(|| format!("unknown camera setting {name}"))?;
        if setting.store != "header" && !profile.records.contains_key(&setting.store) {
            return Err(format!("camera setting {name} is not in the user profile"));
        }
    }
    let mut built = fujimod_settings::build(layout, nor, requested, None)?
        .profile
        .ok_or("the settings layout built no user profile")?;
    built.records.sort_by_key(|record| record.block);
    let mut placed = Vec::new();
    for record in built.records {
        let address = u64::from(record.block) * NOR_UNIT;
        let end = address
            .checked_add(record.bytes.len() as u64)
            .filter(|end| *end <= crate::firmware_file::MAX_BYTES)
            .ok_or("profile journal exceeds the supported flash image size")?;
        let address =
            usize::try_from(address).map_err(|_| "profile journal offset is too large")?;
        if address < nor.len() {
            return Err(
                "profile journal overlaps the installed update or an earlier journal".into(),
            );
        }
        nor.resize(end as usize, 0xff);
        nor[address..].copy_from_slice(&record.bytes);
        placed.push(json!({"built_at": address}));
    }
    place_optics(resolved, nor)?;
    Ok((Value::Array(placed), built.header))
}

/// The registered lens and its factory calibration belong together. With
/// erased correction flags or tone data, still development can fail even
/// though the body identifies the lens and shows its aperture.
fn place_optics(resolved: &ResolvedConfiguration, nor: &mut Vec<u8>) -> Result<(), String> {
    let Some(inputs) = resolved.hardware_inputs() else {
        return Ok(());
    };
    let Some(registration) = inputs
        .lens
        .as_ref()
        .and_then(|lens| lens.registration.as_ref())
    else {
        return Ok(());
    };
    let asset = fujimod_catalog_configuration::bundled_asset(&registration.asset)
        .ok_or_else(|| format!("no lens registration asset {}", registration.asset))?;
    if format!("{:x}", sha2::Sha256::digest(asset)) != registration.sha256 {
        return Err(format!("{} differs from its SHA-256", registration.asset));
    }
    place_regions(nor, &registration.regions, asset)?;

    if let Some(calibration) = &inputs.flash_calibration {
        for record in &calibration.records {
            let data = crate::xpp::hex_bytes(&record.data, "flash calibration")?;
            place_regions(nor, &[(record.flash, data.len() as u64)], &data)?;
        }
    }
    Ok(())
}

/// Split a catalog asset in declaration order, filling only erased flash.
fn place_regions(
    nor: &mut Vec<u8>,
    regions: &[(u64, u64)],
    mut bytes: &[u8],
) -> Result<(), String> {
    for &(address, size) in regions {
        let end = address
            .checked_add(size)
            .filter(|end| *end <= crate::firmware_file::MAX_BYTES)
            .ok_or("optics record exceeds the supported flash image size")?
            as usize;
        let (region, tail) = bytes
            .split_at_checked(size as usize)
            .ok_or("short optics asset")?;
        if nor.len() < end {
            nor.resize(end, 0xff);
        }
        let target = &mut nor[address as usize..end];
        if target.iter().any(|byte| *byte != 0xff) {
            return Err(format!(
                "optics record at {address:#x} overlaps written flash"
            ));
        }
        target.copy_from_slice(region);
        bytes = tail;
    }
    if !bytes.is_empty() {
        return Err("extra bytes in optics asset".into());
    }
    Ok(())
}

/// Where one record's sealed copies lie: back to back from the start of its block.
struct Journal {
    block: u32,
    size: u64,
    parity: u64,
}

/// Patch every sealed copy of one record, or write `fresh` when the journal holds none.
fn place_record(
    store: &str,
    record: &Journal,
    fresh: &[u8],
    changes: &[(u64, Vec<u8>)],
    nor: &mut [u8],
) -> Result<Value, String> {
    let size = usize::try_from(record.size).map_err(|_| "profile record is too large")?;
    let parity = usize::try_from(record.parity).map_err(|_| "parity offset is too large")?;
    let start = usize::try_from(u64::from(record.block) * NOR_UNIT)
        .map_err(|_| "record block is too large")?;
    let mut copies = Vec::new();
    let mut slot = start;
    while let Some(copy) = nor.get(slot..slot + size) {
        if copy.iter().all(|&byte| byte == 0xff) {
            break;
        }
        let mut sealed = copy.to_vec();
        fujimod_settings::seal_journal(&mut sealed, parity)?;
        if sealed != copy {
            return Err(format!(
                "the {store} record copy at {slot:#x} is not sealed"
            ));
        }
        copies.push(slot);
        slot += size;
    }
    if copies.is_empty() {
        nor.get_mut(start..start + fresh.len())
            .ok_or("the profile record is outside the NOR")?
            .copy_from_slice(fresh);
        return Ok(json!({"store": store, "built_at": start}));
    }
    let mut patched = Vec::new();
    for slot in copies {
        let copy = &mut nor[slot..slot + size];
        for (offset, bytes) in changes {
            let offset = usize::try_from(*offset).map_err(|_| "setting offset is too large")?;
            copy.get_mut(offset..offset + bytes.len())
                .filter(|_| offset + bytes.len() <= parity)
                .ok_or("a requested setting lies outside the record's data words")?
                .copy_from_slice(bytes);
        }
        fujimod_settings::seal_journal(copy, parity)?;
        patched.push(json!({"address": slot, "copy": u32::from_le_bytes(copy[..4].try_into().expect("four bytes"))}));
    }
    Ok(json!({"store": store, "copies": patched}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_lenses_have_aperture_labels_and_still_calibration() {
        // Each body's tone curve lies where its firmware reads it.
        for (id, tone) in [("xt20-211", 0x334c000), ("xt2-441", 0x3554a00)] {
            let resolved = ResolvedConfiguration::bundled(id).unwrap();
            let mut nor = Vec::new();
            place_optics(&resolved, &mut nor).unwrap();
            assert_eq!(&nor[0x3820004..0x3820008], &0xabc123f9u32.to_le_bytes());
            assert_eq!(&nor[0x3322532..0x3322534], &170u16.to_le_bytes());
            assert_eq!(&nor[0x3323a4c..0x3323a50], &[0; 4]);
            assert_eq!(&nor[tone..tone + 2], &0x800u16.to_le_bytes());
        }
    }

    #[test]
    fn lens_records_fill_their_erased_regions_in_order() {
        let mut nor = vec![0u8; 4];
        super::place_regions(&mut nor, &[(8, 2), (5, 1)], &[1, 2, 3]).unwrap();
        assert_eq!(nor, [0, 0, 0, 0, 0xff, 3, 0xff, 0xff, 1, 2]);
        assert!(place_regions(&mut nor, &[(u64::MAX, 2)], &[0, 1]).is_err());
        assert!(place_regions(&mut nor, &[(0, 1)], &[1, 2]).is_err());
        // Written flash is not overwritten, and the sizes must match the bytes.
        assert!(super::place_regions(&mut nor, &[(0, 1)], &[9]).is_err());
        assert!(super::place_regions(&mut nor, &[(20, 2)], &[9]).is_err());
    }

    fn record(size: u64, parity: u64) -> Journal {
        Journal {
            block: 1,
            size,
            parity,
        }
    }

    fn sealed(number: u32, fill: u8) -> Vec<u8> {
        let mut copy = vec![fill; 64];
        copy[..4].copy_from_slice(&number.to_le_bytes());
        fujimod_settings::seal_journal(&mut copy, 48).unwrap();
        copy
    }

    #[test]
    fn every_sealed_copy_takes_the_setting_and_is_sealed_again() {
        let mut nor = vec![0xff; 0x2_0000];
        nor[0x1_0000..0x1_0040].copy_from_slice(&sealed(4, 7));
        nor[0x1_0040..0x1_0080].copy_from_slice(&sealed(5, 7));
        nor[0x1_00c0..0x1_0100].copy_from_slice(&sealed(9, 7));
        let before = nor.clone();
        let placed =
            place_record("main", &record(64, 48), &[0; 64], &[(9, vec![2])], &mut nor).unwrap();
        assert_eq!(
            placed,
            json!({"store": "main", "copies": [
                {"address": 0x1_0000, "copy": 4}, {"address": 0x1_0040, "copy": 5},
            ]})
        );
        for (at, number) in [(0x1_0000, 4), (0x1_0040, 5)] {
            let mut expected = sealed(number, 7);
            expected[9] = 2;
            fujimod_settings::seal_journal(&mut expected, 48).unwrap();
            assert_eq!(&nor[at..at + 64], expected.as_slice());
        }
        // The scan stops at the first erased slot, so the copy past it is untouched.
        assert_eq!(nor[0x1_0080..], before[0x1_0080..]);
        assert_eq!(nor[..0x1_0000], before[..0x1_0000]);
    }

    #[test]
    fn an_empty_journal_takes_the_built_record_and_a_broken_copy_is_refused() {
        let mut nor = vec![0xff; 0x2_0000];
        let fresh = sealed(0, 1);
        let placed =
            place_record("main", &record(64, 48), &fresh, &[(9, vec![2])], &mut nor).unwrap();
        assert_eq!(placed, json!({"store": "main", "built_at": 0x1_0000}));
        assert_eq!(&nor[0x1_0000..0x1_0040], fresh.as_slice());
        nor[0x1_0005] ^= 1;
        assert!(
            place_record("main", &record(64, 48), &fresh, &[(9, vec![2])], &mut nor)
                .unwrap_err()
                .contains("is not sealed")
        );
        let mut nor = vec![0xff; 0x2_0000];
        nor[0x1_0000..0x1_0040].copy_from_slice(&sealed(1, 0));
        assert!(
            place_record("main", &record(64, 48), &fresh, &[(50, vec![2])], &mut nor)
                .unwrap_err()
                .contains("outside the record's data words")
        );
    }
}
