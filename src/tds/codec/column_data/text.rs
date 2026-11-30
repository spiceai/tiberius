use super::{reserve_toward_declared, MAX_DECLARED_PREALLOCATION};
use crate::{error::Error, sql_read_bytes::SqlReadBytes, tds::Collation, ColumnData};

pub(crate) async fn decode<R>(
    src: &mut R,
    collation: Option<Collation>,
) -> crate::Result<ColumnData<'static>>
where
    R: SqlReadBytes + Unpin,
{
    let ptr_len = src.read_u8().await? as usize;

    if ptr_len == 0 {
        return Ok(ColumnData::String(None));
    }

    for _ in 0..ptr_len {
        src.read_u8().await?;
    }

    src.read_i32_le().await?; // days
    src.read_u32_le().await?; // second fractions

    let text = match collation {
        // TEXT
        Some(collation) => {
            let encoder = collation.encoding()?;
            let text_len = src.read_u32_le().await? as usize;
            let mut buf = Vec::with_capacity(text_len.min(MAX_DECLARED_PREALLOCATION));

            for _ in 0..text_len {
                let byte = src.read_u8().await?;
                reserve_toward_declared(&mut buf, text_len);
                buf.push(byte);
            }

            encoder
                .decode_without_bom_handling_and_without_replacement(buf.as_ref())
                .ok_or_else(|| Error::Encoding("invalid sequence".into()))?
                .to_string()
        }
        // NTEXT
        None => {
            let text_len = src.read_u32_le().await? as usize / 2;
            let mut buf = Vec::with_capacity(
                text_len.min(MAX_DECLARED_PREALLOCATION / std::mem::size_of::<u16>()),
            );

            for _ in 0..text_len {
                let unit = src.read_u16_le().await?;
                reserve_toward_declared(&mut buf, text_len);
                buf.push(unit);
            }

            String::from_utf16(&buf[..])?
        }
    };

    Ok(ColumnData::String(Some(text.into())))
}

#[cfg(test)]
mod tests {
    use super::{decode, MAX_DECLARED_PREALLOCATION};
    use crate::sql_read_bytes::test_utils::{largest_allocation, IntoSqlReadBytes};
    use crate::tds::Collation;
    use crate::{error::IoErrorKind, ColumnData, Error, SqlReadBytes};
    use bytes::{BufMut, BytesMut};

    /// A TEXT or NTEXT value on the wire: text pointer, timestamp, declared byte length, then `data`.
    fn text(declared_len: u32, data: &[u8]) -> BytesMut {
        let mut buf = BytesMut::new();
        buf.put_u8(16);
        buf.put_slice(&[0; 16]);
        buf.put_i32_le(0);
        buf.put_u32_le(0);
        buf.put_u32_le(declared_len);
        buf.put_slice(data);
        buf
    }

    async fn assert_bounded(
        collation: Option<Collation>,
        encode: fn(&str) -> Vec<u8>,
        over_limit: u32,
    ) {
        let long: String = (0..2 * MAX_DECLARED_PREALLOCATION + 17)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();

        for value in ["abc".to_string(), long] {
            let bytes = encode(&value);
            let mut src = text(bytes.len() as u32, &bytes).into_sql_read_bytes();
            let (decoded, largest) = largest_allocation(decode(&mut src, collation)).await;
            let decoded = decoded.expect("decode must succeed");
            assert!(
                largest <= bytes.len().max(64),
                "a {} byte value reserved {largest} bytes",
                bytes.len()
            );
            assert_eq!(decoded, ColumnData::String(Some(value.into())));
            src.read_u8()
                .await
                .expect_err("decode must consume the whole value");
        }

        let bytes = encode("abc");
        let mut src = text(over_limit, &bytes).into_sql_read_bytes();
        let (decoded, largest) = largest_allocation(decode(&mut src, collation)).await;
        assert!(
            matches!(
                decoded,
                Err(Error::Io {
                    kind: IoErrorKind::UnexpectedEof,
                    ..
                })
            ),
            "{decoded:?}"
        );
        assert_eq!(largest, MAX_DECLARED_PREALLOCATION);
    }

    #[tokio::test]
    async fn text_declared_length_reserves_at_most_the_preallocation_limit() {
        let collation = Some(Collation::new(13632521, 52));
        let over_limit = MAX_DECLARED_PREALLOCATION as u32 + 1;

        assert_bounded(collation, |s| s.as_bytes().to_vec(), over_limit).await;
    }

    #[tokio::test]
    async fn ntext_declared_length_reserves_at_most_the_preallocation_limit() {
        let over_limit = MAX_DECLARED_PREALLOCATION as u32 + 2;

        assert_bounded(
            None,
            |s| s.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            over_limit,
        )
        .await;
    }
}
