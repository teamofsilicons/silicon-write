//! What travels between the backend and the converter: some facts and some files, as they are.

use serde_json::{Value, json};

#[derive(Debug, Default, PartialEq)]
pub struct Parcel {
    pub about: Value,
    pub files: Vec<(String, Vec<u8>)>,
}

impl Parcel {
    pub fn of(name: &str, bytes: Vec<u8>) -> Parcel {
        Parcel { about: Value::Null, files: vec![(name.to_owned(), bytes)] }
    }

    /// Takes a file out.
    pub fn take(&mut self, name: &str) -> Option<Vec<u8>> {
        let at = self.files.iter().position(|(n, _)| n == name)?;
        Some(self.files.swap_remove(at).1)
    }

    /// The length of a JSON line, that line (facts, names and sizes), and then the files one after another.
    pub fn pack(self) -> Vec<u8> {
        let list: Vec<Value> = self.files.iter().map(|(name, bytes)| json!([name, bytes.len()])).collect();
        let head = json!({ "about": self.about, "files": list }).to_string();
        let mut out = Vec::with_capacity(4 + head.len() + self.files.iter().map(|(_, b)| b.len()).sum::<usize>());
        out.extend_from_slice(&(head.len() as u32).to_le_bytes());
        out.extend_from_slice(head.as_bytes());
        for (_, bytes) in self.files {
            out.extend_from_slice(&bytes);
        }
        out
    }

    /// None when the bytes aren't a whole parcel.
    pub fn unpack(bytes: &[u8]) -> Option<Parcel> {
        let (size, rest) = bytes.split_first_chunk::<4>()?;
        let (head, mut rest) = rest.split_at_checked(u32::from_le_bytes(*size) as usize)?;
        let head: Value = serde_json::from_slice(head).ok()?;
        let mut files = vec![];
        for file in head["files"].as_array()? {
            let (bytes, after) = rest.split_at_checked(usize::try_from(file[1].as_u64()?).ok()?)?;
            files.push((file[0].as_str()?.to_owned(), bytes.to_vec()));
            rest = after;
        }
        rest.is_empty().then(|| Parcel { about: head["about"].clone(), files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_parcel_arrives_whole_or_not_at_all() {
        let parcel = || Parcel { about: json!({"format": "pdf"}), files: vec![("tree.json".into(), b"{}".to_vec()), ("empty".into(), vec![]), ("a.png".into(), vec![0, 255, 10])] };
        let packed = parcel().pack();
        assert_eq!(Parcel::unpack(&packed), Some(parcel()));
        for cut in 0..packed.len() {
            assert_eq!(Parcel::unpack(&packed[..cut]), None);
        }
        assert_eq!(Parcel::unpack(&[packed, vec![1]].concat()), None);
        assert_eq!(Parcel::unpack(&[255, 255, 255, 255, 1]), None);
    }
}
