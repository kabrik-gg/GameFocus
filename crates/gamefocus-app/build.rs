use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_path = PathBuf::from("../../app.manifest");
    let ico_path = PathBuf::from("../../assets/app.ico");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let manifest_bytes = fs::read(&manifest_path).expect("read app.manifest");
    let ico_bytes = fs::read(&ico_path).expect("read assets/app.ico");

    let (group_icon_bytes, icon_frames) = parse_ico_for_resources(&ico_bytes);

    // PE resource types sorted ascending: 3 = RT_ICON, 14 = RT_GROUP_ICON, 24 = RT_MANIFEST
    let mut icon_entries: Vec<(u16, Vec<u8>)> = Vec::with_capacity(icon_frames.len());
    for (idx, frame) in icon_frames.into_iter().enumerate() {
        icon_entries.push(((idx + 1) as u16, frame));
    }

    let types: Vec<(u16, Vec<(u16, Vec<u8>)>)> = vec![
        (3, icon_entries),
        (14, vec![(1, group_icon_bytes)]),
        (24, vec![(1, manifest_bytes)]),
    ];

    let obj_bytes = build_rsrc_coff_x86_64(&types);
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let obj_path = out_dir.join("gamefocus_resources.o");
    fs::write(&obj_path, obj_bytes).expect("write gamefocus_resources.o");

    println!("cargo:rustc-link-arg={}", obj_path.display());
}

fn parse_ico_for_resources(ico: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    assert!(ico.len() >= 6, "invalid .ico header");
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert!(ico.len() >= 6 + count * 16, "truncated .ico directory");

    let mut grp = Vec::with_capacity(6 + count * 14);
    grp.extend_from_slice(&ico[0..6]);

    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        let off = 6 + i * 16;
        let entry = &ico[off..off + 16];
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let img_off = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        assert!(img_off + size <= ico.len(), "truncated .ico frame");

        grp.extend_from_slice(&entry[0..12]);
        grp.extend_from_slice(&((i + 1) as u16).to_le_bytes());

        frames.push(ico[img_off..img_off + size].to_vec());
    }

    (grp, frames)
}

fn build_rsrc_coff_x86_64(types: &[(u16, Vec<(u16, Vec<u8>)>)]) -> Vec<u8> {
    // 3-level resource tree: Root -> Type -> Name(ID) -> Language(0x0409) -> DataEntry -> Payload
    let mut rsrc = Vec::new();
    let total_types = types.len();
    let total_ids: usize = types.iter().map(|(_, ids)| ids.len()).sum();

    // Reserve root directory: 16 + 8 * total_types
    let root_size = 16 + 8 * total_types;
    let type_dirs_start = root_size;
    let type_dirs_size: usize = types.iter().map(|(_, ids)| 16 + 8 * ids.len()).sum();
    let lang_dirs_start = type_dirs_start + type_dirs_size;
    let lang_dirs_size = total_ids * (16 + 8);
    let data_entries_start = lang_dirs_start + lang_dirs_size;
    let data_entries_size = total_ids * 16;
    let payloads_start = data_entries_start + data_entries_size;

    rsrc.resize(payloads_start, 0u8);

    // Helper to write IMAGE_RESOURCE_DIRECTORY header (ID entries only)
    let write_dir_header = |buf: &mut [u8], pos: usize, id_count: u16| {
        buf[pos..pos + 12].fill(0);
        buf[pos + 12..pos + 14].copy_from_slice(&0u16.to_le_bytes());
        buf[pos + 14..pos + 16].copy_from_slice(&id_count.to_le_bytes());
    };

    write_dir_header(&mut rsrc, 0, total_types as u16);

    let mut cur_type_dir = type_dirs_start;
    let mut cur_lang_dir = lang_dirs_start;
    let mut cur_data_entry = data_entries_start;
    let mut relocations: Vec<u32> = Vec::with_capacity(total_ids);

    for (t_idx, (res_type, items)) in types.iter().enumerate() {
        let root_entry_pos = 16 + t_idx * 8;
        rsrc[root_entry_pos..root_entry_pos + 4]
            .copy_from_slice(&(*res_type as u32).to_le_bytes());
        rsrc[root_entry_pos + 4..root_entry_pos + 8]
            .copy_from_slice(&(0x8000_0000u32 | (cur_type_dir as u32)).to_le_bytes());

        write_dir_header(&mut rsrc, cur_type_dir, items.len() as u16);
        let type_entries_base = cur_type_dir + 16;

        for (i_idx, (res_id, payload)) in items.iter().enumerate() {
            let id_entry_pos = type_entries_base + i_idx * 8;
            rsrc[id_entry_pos..id_entry_pos + 4]
                .copy_from_slice(&(*res_id as u32).to_le_bytes());
            rsrc[id_entry_pos + 4..id_entry_pos + 8]
                .copy_from_slice(&(0x8000_0000u32 | (cur_lang_dir as u32)).to_le_bytes());

            // Language directory (1 entry: 0x0409)
            write_dir_header(&mut rsrc, cur_lang_dir, 1);
            let lang_entry_pos = cur_lang_dir + 16;
            rsrc[lang_entry_pos..lang_entry_pos + 4].copy_from_slice(&0x0409u32.to_le_bytes());
            rsrc[lang_entry_pos + 4..lang_entry_pos + 8]
                .copy_from_slice(&(cur_data_entry as u32).to_le_bytes());

            // Align payload to 4 bytes
            while rsrc.len() % 4 != 0 {
                rsrc.push(0);
            }
            let payload_off = rsrc.len() as u32;
            rsrc.extend_from_slice(payload);

            // IMAGE_RESOURCE_DATA_ENTRY (OffsetToData = payload_off, needs ADDR32NB relocation)
            rsrc[cur_data_entry..cur_data_entry + 4].copy_from_slice(&payload_off.to_le_bytes());
            rsrc[cur_data_entry + 4..cur_data_entry + 8]
                .copy_from_slice(&(payload.len() as u32).to_le_bytes());
            rsrc[cur_data_entry + 8..cur_data_entry + 12].copy_from_slice(&0u32.to_le_bytes());
            rsrc[cur_data_entry + 12..cur_data_entry + 16].copy_from_slice(&0u32.to_le_bytes());
            relocations.push(cur_data_entry as u32);

            cur_lang_dir += 24;
            cur_data_entry += 16;
        }

        cur_type_dir += 16 + items.len() * 8;
    }

    while rsrc.len() % 4 != 0 {
        rsrc.push(0);
    }

    let raw_data_ptr = 20u32 + 40u32;
    let relocs_ptr = raw_data_ptr + rsrc.len() as u32;
    let symtab_ptr = relocs_ptr + (relocations.len() as u32) * 10u32;

    let mut coff = Vec::with_capacity(symtab_ptr as usize + 18 + 4);

    // COFF File Header (20 bytes)
    coff.extend_from_slice(&0x8664u16.to_le_bytes()); // IMAGE_FILE_MACHINE_AMD64
    coff.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    coff.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    coff.extend_from_slice(&symtab_ptr.to_le_bytes()); // PointerToSymbolTable
    coff.extend_from_slice(&1u32.to_le_bytes()); // NumberOfSymbols
    coff.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    coff.extend_from_slice(&0u16.to_le_bytes()); // Characteristics

    // Section Header ".rsrc" (40 bytes)
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    coff.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    coff.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    coff.extend_from_slice(&raw_data_ptr.to_le_bytes()); // PointerToRawData
    coff.extend_from_slice(&relocs_ptr.to_le_bytes()); // PointerToRelocations
    coff.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    coff.extend_from_slice(&(relocations.len() as u16).to_le_bytes()); // NumberOfRelocations
    coff.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    // IMAGE_SCN_CNT_INITIALIZED_DATA (0x40) | IMAGE_SCN_MEM_READ (0x40000000)
    coff.extend_from_slice(&0x4000_0040u32.to_le_bytes());

    // Section raw data
    coff.extend_from_slice(&rsrc);

    // COFF Relocations (10 bytes each): IMAGE_REL_AMD64_ADDR32NB = 0x0003
    for va in relocations {
        coff.extend_from_slice(&va.to_le_bytes());
        coff.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex = 0 (.rsrc)
        coff.extend_from_slice(&3u16.to_le_bytes()); // IMAGE_REL_AMD64_ADDR32NB
    }

    // Symbol Table (18 bytes): ".rsrc" static symbol at section 1
    coff.extend_from_slice(b".rsrc\0\0\0");
    coff.extend_from_slice(&0u32.to_le_bytes()); // Value
    coff.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber (1-based)
    coff.extend_from_slice(&0u16.to_le_bytes()); // Type
    coff.push(3); // IMAGE_SYM_CLASS_STATIC
    coff.push(0); // NumberOfAuxSymbols

    // Empty String Table (4-byte size header)
    coff.extend_from_slice(&4u32.to_le_bytes());

    coff
}
