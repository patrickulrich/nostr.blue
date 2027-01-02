//! Symmetric, lowercase-normalized `kind 30405` Collection mutual-acknowledgment
//! verification so neither curator nor merchant can spoof collection membership.

use super::normalize_coordinate;

/// Result of verifying a `kind 30405` collection's product list against the
/// mutual-acknowledgment rule (same-author products are auto-verified; third-party
/// products require a back-reference `a` tag to the collection coordinate).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedCollectionSplit {
    pub verified_coordinates: Vec<String>,
    pub unverified_coordinates: Vec<String>,
}

/// Partition a collection's product coordinates into mutually verified vs unverified
/// using case-normalized hex pubkeys and coordinates on both sides.
pub fn verify_collection_products<F>(
    collection_coordinate: &str,
    collection_author: &str,
    product_coordinates: &[String],
    lookup_product_backrefs: F,
) -> VerifiedCollectionSplit
where
    F: Fn(&str) -> Option<(String, Vec<String>)>,
{
    let col_coord_norm = normalize_coordinate(collection_coordinate)
        .unwrap_or_else(|| collection_coordinate.trim().to_ascii_lowercase());
    let col_author_norm = collection_author.trim().to_ascii_lowercase();

    let mut verified = Vec::new();
    let mut unverified = Vec::new();
    for coord in product_coordinates {
        let Some((author_pk, collections)) = lookup_product_backrefs(coord) else {
            let same_author = coord
                .split(':')
                .nth(1)
                .map(|pk| pk.trim().eq_ignore_ascii_case(&col_author_norm))
                .unwrap_or(false);
            if same_author {
                verified.push(coord.clone());
            } else {
                unverified.push(coord.clone());
            }
            continue;
        };
        let same_author = author_pk.trim().eq_ignore_ascii_case(&col_author_norm);
        let back_acked = collections.iter().any(|c| {
            normalize_coordinate(c)
                .map(|n| n == col_coord_norm)
                .unwrap_or_else(|| c.trim().eq_ignore_ascii_case(&col_coord_norm))
        });
        if same_author || back_acked {
            verified.push(coord.clone());
        } else {
            unverified.push(coord.clone());
        }
    }
    VerifiedCollectionSplit {
        verified_coordinates: verified,
        unverified_coordinates: unverified,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collection_mutual_ack_case_normalized() {
        let col_author = "a".repeat(64);
        let col_author_upper = "A".repeat(64);
        let other = "b".repeat(64);
        let col_coord = format!("30405:{col_author}:summer");
        let col_coord_mixed = format!("30405:{col_author_upper}:summer");
        let own_prod = format!("30402:{col_author}:hat");
        let acked_prod = format!("30402:{other}:mug");
        let unacked_prod = format!("30402:{other}:book");

        let split = verify_collection_products(
            &col_coord,
            &col_author,
            &[own_prod.clone(), acked_prod.clone(), unacked_prod.clone()],
            |coord| {
                if coord == own_prod {
                    Some((col_author_upper.clone(), vec![]))
                } else if coord == acked_prod {
                    Some((other.clone(), vec![col_coord_mixed.clone()]))
                } else {
                    Some((other.clone(), vec![]))
                }
            },
        );
        assert_eq!(split.verified_coordinates, vec![own_prod, acked_prod]);
        assert_eq!(split.unverified_coordinates, vec![unacked_prod]);
    }
}
