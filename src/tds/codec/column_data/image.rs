use super::{reserve_toward_declared, MAX_DECLARED_PREALLOCATION};
use crate::{sql_read_bytes::SqlReadBytes, ColumnData};

pub(crate) async fn decode<R>(src: &mut R) -> crate::Result<ColumnData<'static>>
where
    R: SqlReadBytes + Unpin,
{
    let ptr_len = src.read_u8().await? as usize;

    if ptr_len == 0 {
        return Ok(ColumnData::Binary(None));
    }

    for _ in 0..ptr_len {
        src.read_u8().await?;
    }

    src.read_i32_le().await?; // days
    src.read_u32_le().await?; // second fractions

    let len = src.read_u32_le().await? as usize;
    let mut buf = Vec::with_capacity(len.min(MAX_DECLARED_PREALLOCATION));

    for _ in 0..len {
        let byte = src.read_u8().await?;
        reserve_toward_declared(&mut buf, len);
        buf.push(byte);
    }

    Ok(ColumnData::Binary(Some(buf.into())))
}

#[cfg(test)]
mod tests {
    use super::{decode, MAX_DECLARED_PREALLOCATION};
    use crate::sql_read_bytes::test_utils::{largest_allocation, IntoSqlReadBytes};
    use crate::{error::IoErrorKind, ColumnData, Error, SqlReadBytes};
    use bytes::{BufMut, BytesMut};
    use std::borrow::Cow;

    /// An IMAGE value on the wire: text pointer, timestamp, declared length, then `data`.
    fn image(declared_len: u32, data: &[u8]) -> BytesMut {
        let mut buf = BytesMut::new();
        buf.put_u8(16);
        buf.put_slice(&[0; 16]);
        buf.put_i32_le(0);
        buf.put_u32_le(0);
        buf.put_u32_le(declared_len);
        buf.put_slice(data);
        buf
    }

    #[tokio::test]
    async fn declared_length_reserves_at_most_the_preallocation_limit() {
        let long: Vec<u8> = (0..2 * MAX_DECLARED_PREALLOCATION + 17)
            .map(|i| (i % 251) as u8)
            .collect();

        for value in [b"abc".to_vec(), long] {
            let mut src = image(value.len() as u32, &value).into_sql_read_bytes();
            let decoded = decode(&mut src).await.expect("decode must succeed");
            match &decoded {
                ColumnData::Binary(Some(Cow::Owned(bytes))) => {
                    assert_eq!(
                        bytes.capacity(),
                        bytes.len(),
                        "decoded value kept spare capacity"
                    )
                }
                other => panic!("expected an owned binary value, got {other:?}"),
            }
            assert_eq!(decoded, ColumnData::Binary(Some(value.into())));
            src.read_u8()
                .await
                .expect_err("decode must consume the whole value");
        }

        let declared_len = MAX_DECLARED_PREALLOCATION as u32 + 1;
        let mut src = image(declared_len, b"abc").into_sql_read_bytes();
        let (value, largest) = largest_allocation(decode(&mut src)).await;
        assert!(
            matches!(
                value,
                Err(Error::Io {
                    kind: IoErrorKind::UnexpectedEof,
                    ..
                })
            ),
            "{value:?}"
        );
        assert_eq!(largest, MAX_DECLARED_PREALLOCATION);
    }
}
