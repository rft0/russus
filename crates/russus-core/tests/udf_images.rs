//! Reads real UDF images and compares them with the folder they were built
//! from. Skipped unless the variables are set:
//!
//!   RUSSUS_TEST_UDF_DIR   the source folder
//!   RUSSUS_TEST_UDF_ISOS  ISO paths separated by ';' (e.g. UDF 1.02 and 2.50)

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use russus_core::udf::{ExtentReader, Udf};

fn collect(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().into_owned();
        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if e.file_type().unwrap().is_dir() {
            out.insert(path.clone(), None);
            collect(&e.path(), &path, out);
        } else {
            out.insert(path, Some(std::fs::read(e.path()).unwrap()));
        }
    }
}

#[test]
fn udf_images_match_source_folder() {
    let (Ok(dir), Ok(isos)) = (std::env::var("RUSSUS_TEST_UDF_DIR"), std::env::var("RUSSUS_TEST_UDF_ISOS")) else {
        eprintln!("RUSSUS_TEST_UDF_DIR / RUSSUS_TEST_UDF_ISOS not set, skipping");
        return;
    };
    let mut expected = BTreeMap::new();
    collect(Path::new(&dir), "", &mut expected);

    for iso in isos.split(';').filter(|s| !s.is_empty()) {
        let mut udf = Udf::open(BufReader::new(File::open(iso).unwrap())).unwrap_or_else(|e| panic!("{iso}: {e}"));
        let entries = udf.walk().unwrap();
        let mut found = BTreeMap::new();
        for e in &entries {
            let data = if e.is_dir {
                None
            } else {
                let mut buf = Vec::new();
                ExtentReader::for_entry(File::open(iso).unwrap(), e).read_to_end(&mut buf).unwrap();
                Some(buf)
            };
            found.insert(e.path.clone(), data);
        }
        let missing: Vec<_> = expected.keys().filter(|k| !found.contains_key(*k)).collect();
        let extra: Vec<_> = found.keys().filter(|k| !expected.contains_key(*k)).collect();
        assert!(missing.is_empty() && extra.is_empty(), "{iso}: missing {missing:?}, extra {extra:?}");
        for (path, data) in &expected {
            assert!(found[path] == *data, "{iso}: content of {path} differs");
        }
        println!("{iso}: volume '{}', {} entries match", udf.volume_id, entries.len());
    }
}
