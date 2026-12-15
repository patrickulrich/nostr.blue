//! Product filtering and sorting for the shop store
//!
//! Provides client-side filtering by category, price, format, visibility,
//! merchant, collection, stock, and search query. Also includes sort options
//! and Nostr filter builders for fetching products/reviews.

use super::*;

/// Filter state for client-side filtering
#[derive(Clone, Debug, Default)]
pub struct ShopFilterState {
    /// Filter by category
    pub category: Option<String>,
    /// Minimum price in sats
    pub min_price_sats: Option<u64>,
    /// Maximum price in sats
    pub max_price_sats: Option<u64>,
    /// Filter by product format
    pub format: Option<ProductFormat>,
    /// Filter by visibility
    pub visibility: Option<ProductVisibility>,
    /// Filter by merchant pubkey
    pub merchant_pubkey: Option<String>,
    /// Filter by collection
    pub collection: Option<String>,
    /// Search query (matches title, description)
    pub search_query: Option<String>,
    /// In stock only
    pub in_stock_only: bool,
}

impl ShopFilterState {
    /// Check if any filters are active
    pub fn is_empty(&self) -> bool {
        self.category.is_none()
            && self.min_price_sats.is_none()
            && self.max_price_sats.is_none()
            && self.format.is_none()
            && self.visibility.is_none()
            && self.merchant_pubkey.is_none()
            && self.collection.is_none()
            && self.search_query.is_none()
            && !self.in_stock_only
    }
}

/// Filter products based on filter state
pub fn filter_products(products: &[Product], filters: &ShopFilterState) -> Vec<Product> {
    products
        .iter()
        .filter(|product| {
            if let Some(price_sats) = product.price.to_sats() {
                if let Some(min) = filters.min_price_sats
                    && price_sats < min {
                        return false;
                    }
                if let Some(max) = filters.max_price_sats
                    && price_sats > max {
                        return false;
                    }
            } else if filters.min_price_sats.is_some() || filters.max_price_sats.is_some() {
                return false;
            }
            if let Some(category) = &filters.category
                && !product
                    .categories
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(category))
                {
                    return false;
                }
            if let Some(format) = &filters.format
                && &product.format != format {
                    return false;
                }
            if let Some(visibility) = &filters.visibility {
                if &product.visibility != visibility {
                    return false;
                }
            } else if !product.is_visible() {
                return false;
            }
            if let Some(pubkey) = &filters.merchant_pubkey
                && &product.pubkey != pubkey {
                    return false;
                }
            if let Some(collection) = &filters.collection
                && !product.collections.contains(collection) {
                    return false;
                }
            if filters.in_stock_only && !product.is_in_stock() {
                return false;
            }
            if let Some(query) = &filters.search_query {
                let query_lower = query.to_lowercase();
                let matches_title = product.title.to_lowercase().contains(&query_lower);
                let matches_description = product
                    .description
                    .as_ref()
                    .map(|d| d.to_lowercase().contains(&query_lower))
                    .unwrap_or(false);
                let matches_summary = product
                    .summary
                    .as_ref()
                    .map(|s| s.to_lowercase().contains(&query_lower))
                    .unwrap_or(false);
                let matches_category = product
                    .categories
                    .iter()
                    .any(|c| c.to_lowercase().contains(&query_lower));
                if !matches_title && !matches_description && !matches_summary && !matches_category {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
}

/// Sort options for products
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ProductSortBy {
    #[default]
    Newest,
    TrustedSellers,
    Oldest,
    PriceLow,
    PriceHigh,
    Rating,
    Title,
}

impl ProductSortBy {
    pub fn label(&self) -> &'static str {
        match self {
            ProductSortBy::Newest => "Newest First",
            ProductSortBy::TrustedSellers => "Trusted Sellers",
            ProductSortBy::Oldest => "Oldest First",
            ProductSortBy::PriceLow => "Price: Low to High",
            ProductSortBy::PriceHigh => "Price: High to Low",
            ProductSortBy::Rating => "Highest Rated",
            ProductSortBy::Title => "Alphabetical",
        }
    }
}

/// Sort products
pub fn sort_products(products: &mut [Product], sort_by: ProductSortBy) {
    match sort_by {
        ProductSortBy::Newest | ProductSortBy::TrustedSellers => {
            products.sort_by_key(|b| std::cmp::Reverse(b.created_at))
        }
        ProductSortBy::Oldest => products.sort_by_key(|a| a.created_at),
        ProductSortBy::PriceLow => products.sort_by(|a, b| {
            let a_sats = a.price.to_sats().unwrap_or(u64::MAX);
            let b_sats = b.price.to_sats().unwrap_or(u64::MAX);
            a_sats.cmp(&b_sats)
        }),
        ProductSortBy::PriceHigh => products.sort_by(|a, b| {
            let a_sats = a.price.to_sats().unwrap_or(0);
            let b_sats = b.price.to_sats().unwrap_or(0);
            b_sats.cmp(&a_sats)
        }),
        ProductSortBy::Rating => {
            products.sort_by_cached_key(|p| {
                let rating = get_product_average_rating(&p.coordinate).unwrap_or(0.0);
                std::cmp::Reverse(rating.to_bits())
            });
        }
        ProductSortBy::Title => {
            products.sort_by_cached_key(|p| p.title.to_lowercase());
        }
    }
}

/// Sort products with optional Brainstorm GrapeRank trusted-seller rank order.
///
/// For `ProductSortBy::TrustedSellers`, listings from trusted sellers sort
/// first in ascending 0-based rank order (newest-first tie-break), followed by
/// unranked sellers newest-first.
pub fn sort_products_with_trust(
    products: &mut [Product],
    sort_by: ProductSortBy,
    trusted_ranks: &HashMap<String, usize>,
) {
    if sort_by == ProductSortBy::TrustedSellers {
        products.sort_by(|a, b| {
            let ra = trusted_ranks
                .get(&a.pubkey.to_ascii_lowercase())
                .copied()
                .unwrap_or(usize::MAX);
            let rb = trusted_ranks
                .get(&b.pubkey.to_ascii_lowercase())
                .copied()
                .unwrap_or(usize::MAX);
            ra.cmp(&rb).then_with(|| b.created_at.cmp(&a.created_at))
        });
    } else {
        sort_products(products, sort_by);
    }
}


/// Build filter for fetching products by author (merchant)
pub fn products_filter_by_author(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .author(pubkey)
        .limit(limit)
}

/// Build filter for fetching a specific product by coordinate
pub fn product_filter_by_coordinate(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .author(pubkey)
        .identifier(identifier)
}

/// Build filter for fetching reviews for a product
pub fn reviews_filter_for_product(product_coordinate: &str, limit: usize) -> Filter {
    let d_prefix = format!("a:{}", product_coordinate);
    Filter::new()
        .kind(Kind::Custom(KIND_REVIEW))
        .custom_tag(SingleLetterTag::from_char('d').unwrap(), d_prefix)
        .limit(limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::ProductPrice;

    fn sample_product(id: &str, pubkey: &str, created_at: u64) -> Product {
        Product {
            event_id: id.to_string(),
            pubkey: pubkey.to_string(),
            d_tag: id.to_string(),
            coordinate: format!("30402:{pubkey}:{id}"),
            naddr: format!("naddr_{id}"),
            title: id.to_string(),
            summary: None,
            description: None,
            price: ProductPrice::new(1000.0, "sats"),
            images: Vec::new(),
            categories: Vec::new(),
            format: ProductFormat::Digital,
            product_type: ProductType::Simple,
            visibility: ProductVisibility::OnSale,
            stock: Some(1),
            specs: Vec::new(),
            shipping_options: Vec::new(),
            collections: Vec::new(),
            condition: None,
            location: None,
            geohash: None,
            weight: None,
            dimensions: None,
            download_url: None,
            license_key: None,
            content_hash: None,
            file_size: None,
            file_type: None,
            status: None,
            parent_product: None,
            published_at: Some(created_at),
            created_at,
        }
    }

    #[test]
    fn sort_products_with_trust_orders_by_rank_then_newest_then_unranked() {
        let mut items = vec![
            sample_product("unranked_new", "cccc", 999),
            sample_product("rank1_old", "bbbb", 100),
            sample_product("rank0_old", "aaaa", 50),
            sample_product("rank0_new", "aaaa", 200),
            sample_product("unranked_old", "dddd", 10),
        ];
        let mut ranks = HashMap::new();
        ranks.insert("aaaa".to_string(), 0);
        ranks.insert("bbbb".to_string(), 1);

        sort_products_with_trust(&mut items, ProductSortBy::TrustedSellers, &ranks);
        let order: Vec<&str> = items.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "rank0_new",
                "rank0_old",
                "rank1_old",
                "unranked_new",
                "unranked_old"
            ]
        );
    }
}
