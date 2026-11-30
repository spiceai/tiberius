use super::reserve_toward_declared;
use crate::sql_read_bytes::SqlReadBytes;

// Decode a partially length-prefixed type.
pub(crate) async fn decode<R>(src: &mut R, len: usize) -> crate::Result<Option<Vec<u8>>>
where
    R: SqlReadBytes + Unpin,
{
    match len {
        // Fixed size
        len if len < 0xffff => {
            let len = src.read_u16_le().await? as u64;

            match len {
                // NULL
                0xffff => Ok(None),
                _ => {
                    let mut data = Vec::with_capacity(len as usize);

                    for _ in 0..len {
                        data.push(src.read_u8().await?);
                    }

                    Ok(Some(data))
                }
            }
        }
        // Unknown size, length-prefixed blobs
        _ => {
            let len = src.read_u64_le().await?;

            // A server can declare a total it never sends, so nothing is reserved up front.
            let declared = match len {
                // NULL
                0xffffffffffffffff => return Ok(None),
                // Unknown size
                0xfffffffffffffffe => None,
                // Known size
                _ => Some(usize::try_from(len).unwrap_or(usize::MAX)),
            };

            let mut data = Vec::new();

            let mut chunk_data_left = 0;

            loop {
                if chunk_data_left == 0 {
                    // We have no chunk. Start a new one.
                    let chunk_size = src.read_u32_le().await? as usize;

                    if chunk_size == 0 {
                        break; // found a sentinel, we're done
                    } else {
                        chunk_data_left = chunk_size
                    }
                } else {
                    // Just read a byte
                    let byte = src.read_u8().await?;
                    chunk_data_left -= 1;

                    if let Some(declared) = declared {
                        reserve_toward_declared(&mut data, declared);
                    }
                    data.push(byte);
                }
            }

            Ok(Some(data))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::decode;
    use crate::sql_read_bytes::test_utils::{largest_allocation, IntoSqlReadBytes};
    use crate::{error::IoErrorKind, Error};
    use bytes::{BufMut, BytesMut};

    /// A PLP value on the wire: the declared total, each chunk after its length, then the terminator.
    fn plp(declared_total: u64, chunks: &[&[u8]]) -> BytesMut {
        let mut buf = BytesMut::new();
        buf.put_u64_le(declared_total);
        for chunk in chunks {
            buf.put_u32_le(chunk.len() as u32);
            buf.put_slice(chunk);
        }
        buf.put_u32_le(0);
        buf
    }

    #[tokio::test]
    async fn declared_lengths_do_not_size_the_buffer() {
        let declared_totals = [
            3,
            1 << 20,
            (1 << 32) + 1,
            0xfffffffffffffffd,
            0xfffffffffffffffe,
        ];

        for declared_total in declared_totals {
            for (chunks, expected) in [
                (&[b"ab".as_slice(), b"c"][..], b"abc".as_slice()),
                (&[], b""),
            ] {
                let mut src = plp(declared_total, chunks).into_sql_read_bytes();

                let (data, largest) = largest_allocation(decode(&mut src, 0xffff)).await;
                let data = data
                    .expect("decode must succeed")
                    .expect("value must not be NULL");

                assert_eq!(data, expected, "declared total {declared_total}");
                assert!(
                    data.capacity() <= 64,
                    "declared total {declared_total} kept {} bytes for {} bytes of data",
                    data.capacity(),
                    data.len()
                );
                assert!(
                    largest <= 64,
                    "declared total {declared_total} reserved {largest} bytes"
                );
                if !expected.is_empty() {
                    assert!(largest > 0, "allocation not observed");
                }
            }
        }

        // A total declared far above the bytes that arrive keeps at most twice what arrived.
        let arrived = vec![0x5a; 100_000];
        let mut src = plp(10 << 20, &[&arrived]).into_sql_read_bytes();
        let data = decode(&mut src, 0xffff)
            .await
            .expect("decode must succeed")
            .expect("value must not be NULL");
        assert_eq!(data, arrived);
        assert!(
            data.capacity() <= 2 * data.len(),
            "kept {} bytes for {} bytes of data",
            data.capacity(),
            data.len()
        );

        // A chunk that declares more bytes than arrive.
        let mut buf = BytesMut::new();
        buf.put_u64_le(0xfffffffffffffffe);
        buf.put_u32_le(u32::MAX);
        buf.put_slice(b"abc");
        let mut src = buf.into_sql_read_bytes();

        let (data, largest) = largest_allocation(decode(&mut src, 0xffff)).await;

        assert!(
            matches!(
                data,
                Err(Error::Io {
                    kind: IoErrorKind::UnexpectedEof,
                    ..
                })
            ),
            "{data:?}"
        );
        assert!(largest <= 64, "reserved {largest} bytes");
    }
}
