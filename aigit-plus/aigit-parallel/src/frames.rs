use super::Operation;
use aigit_plugin_kit::{Error, Result, err};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::Path;

pub fn append_operations(path: &Path, operations: &[&Operation]) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut bytes = Vec::new();
    let mut frame = Vec::new();
    for operation in operations {
        frame.clear();
        encode_operation(&mut frame, operation)?;
        let length =
            u32::try_from(frame.len()).map_err(|_| Error::new("resource", "操作记录太大"))?;
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(&frame);
    }
    file.write_all(&bytes)?;
    Ok(())
}

fn encode_operation(frame: &mut Vec<u8>, operation: &Operation) -> Result<()> {
    append_field(frame, operation.change.as_bytes())?;
    append_field(frame, operation.resource.as_bytes())?;
    append_field(frame, operation.owner.as_bytes())?;
    append_field(frame, operation.blob.as_bytes())?;
    append_field(frame, operation.kind.as_bytes())?;
    frame.extend_from_slice(&operation.created.to_le_bytes());
    Ok(())
}

fn append_field(output: &mut Vec<u8>, field: &[u8]) -> Result<()> {
    let length = u32::try_from(field.len()).map_err(|_| Error::new("resource", "操作字段太大"))?;
    output.extend_from_slice(&length.to_le_bytes());
    output.extend_from_slice(field);
    Ok(())
}

pub fn read_operation_frame(reader: &mut BufReader<File>) -> Result<Option<(u64, Operation)>> {
    let mut first = [0u8; 1];
    if reader.read(&mut first)? == 0 {
        return Ok(None);
    }
    let mut length_bytes = [0u8; 4];
    length_bytes[0] = first[0];
    reader.read_exact(&mut length_bytes[1..])?;
    let length = u32::from_le_bytes(length_bytes) as usize;
    let mut frame = vec![0u8; length];
    reader.read_exact(&mut frame)?;
    Ok(Some((4 + length as u64, decode_operation(&frame)?)))
}

fn decode_operation(frame: &[u8]) -> Result<Operation> {
    let mut cursor = 0;
    let change = read_field(frame, &mut cursor)?;
    let resource = read_field(frame, &mut cursor)?;
    let owner = read_field(frame, &mut cursor)?;
    let blob = read_field(frame, &mut cursor)?;
    let kind = read_field(frame, &mut cursor)?;
    if cursor + 8 != frame.len() {
        return err("format", "操作记录长度不正确");
    }
    let mut created_bytes = [0u8; 8];
    created_bytes.copy_from_slice(&frame[cursor..]);
    Ok(Operation {
        change: String::from_utf8(change).map_err(|_| Error::new("format", "操作 change 无效"))?,
        resource: String::from_utf8(resource)
            .map_err(|_| Error::new("format", "操作资源名无效"))?,
        owner: String::from_utf8(owner).map_err(|_| Error::new("format", "操作 owner 无效"))?,
        blob: String::from_utf8(blob).map_err(|_| Error::new("format", "操作 blob 无效"))?,
        kind: String::from_utf8(kind).map_err(|_| Error::new("format", "操作类型无效"))?,
        created: i64::from_le_bytes(created_bytes),
    })
}

fn read_field(frame: &[u8], cursor: &mut usize) -> Result<Vec<u8>> {
    if *cursor + 4 > frame.len() {
        return err("format", "操作字段缺少长度");
    }
    let mut length_bytes = [0u8; 4];
    length_bytes.copy_from_slice(&frame[*cursor..*cursor + 4]);
    *cursor += 4;
    let length = u32::from_le_bytes(length_bytes) as usize;
    let end = (*cursor)
        .checked_add(length)
        .ok_or_else(|| Error::new("format", "操作字段长度溢出"))?;
    if end > frame.len() {
        return err("format", "操作字段超出记录");
    }
    let field = frame[*cursor..end].to_vec();
    *cursor = end;
    Ok(field)
}
