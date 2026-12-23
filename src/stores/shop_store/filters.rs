//! Product filtering, dynamic facets, product-family grouping, and sorting
//! for the shop store.

use super::*;
use nostrblue_protocol::nip99_commerce::{
    compute_variation_axes, extract_variation_attributes, geohash_matches_with_neighbors,
    interleave_by_merchant, resolve_family_key, VariationAxis,
};
use std::collections::BTreeMap;

/// Filter state for client-side faceted filtering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShopFilterState {
    /// Filter by category tag
    pub category: Option<String>,
    /// Minimum price in sats
    pub min_price_sats: Option<u64>,
    /// Maximum price in sats
    pub max_price_sats: Option<u64>,
    /// Filter by product format (digital / physical)
    pub format: Option<ProductFormat>,
    /// Filter by visibility
    pub visibility: Option<ProductVisibility>,
    /// Filter by merchant pubkey
    pub merchant_pubkey: Option<String>,
    /// Filter by collection coordinate
    pub collection: Option<String>,
    /// Search query (matches title, description, summary, categories, location)
    pub search_query: Option<String>,
    /// In stock only (excludes sold / stock == 0)
    pub in_stock_only: bool,
    /// Product condition filter ("new", "like_new", "used", "refurbished", etc.)
    pub condition: Option<String>,
    /// Geohash center prefix for "Around Me" filtering (with 8-neighbor coverage)
    pub geohash_prefix: Option<String>,
    /// Geohash precision (`3` ≈ 150km, `4` ≈ 20km, `5` ≈ 5km). Defaults to 4.
    pub geohash_precision: usize,
    /// Only show merchants in the signed-in user's Web of Trust / trusted set
    pub wot_only: bool,
    /// Only show products with at least one Kind-31555 review
    pub reviewed_only: bool,
}

impl ShopFilterState {
    /// Count of user-visible active filters (for FilterSheet badge).
    pub fn active_filter_count(&self) -> usize {
        let mut count = 0;
        if self.category.is_some() {
            count += 1;
        }
        if self.min_price_sats.is_some() || self.max_price_sats.is_some() {
            count += 1;
        }
        if self.format.is_some() {
            count += 1;
        }
        if self.condition.is_some() {
            count += 1;
        }
        if self.in_stock_only {
            count += 1;
        }
        if self.geohash_prefix.is_some() {
            count += 1;
        }
        if self.wot_only {
            count += 1;
        }
        if self.reviewed_only {
            count += 1;
        }
        count
    }

    /// Check if any filters are active.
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
            && self.condition.is_none()
            && self.geohash_prefix.is_none()
            && !self.wot_only
            && !self.reviewed_only
    }
}

/// Dynamic catalog facets derived from loaded products so filter controls never
/// present empty dead-end choices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CatalogFacets {
    pub categories: Vec<(String, usize)>,
    pub conditions: Vec<(String, usize)>,
    pub physical_count: usize,
    pub digital_count: usize,
    pub in_stock_count: usize,
    pub geolocated_count: usize,
    pub merchant_count: usize,
}

/// Compute dynamic facets across a catalog slice.
pub fn compute_catalog_facets(products: &[Product]) -> CatalogFacets {
    let mut cat_counts: HashMap<String, usize> = HashMap::new();
    let mut cond_counts: HashMap<String, usize> = HashMap::new();
    let mut merchants: HashSet<&str> = HashSet::new();
    let mut physical_count = 0usize;
    let mut digital_count = 0usize;
    let mut in_stock_count = 0usize;
    let mut geolocated_count = 0usize;

    for p in products {
        if !p.is_visible() {
            continue;
        }
        merchants.insert(p.pubkey.as_str());
        if p.format.is_physical() {
            physical_count += 1;
        } else {
            digital_count += 1;
        }
        if p.is_in_stock() && !p.is_sold() {
            in_stock_count += 1;
        }
        if p.geohash.as_deref().is_some_and(|g| !g.trim().is_empty()) {
            geolocated_count += 1;
        }
        for c in &p.categories {
            let clean = c.trim().to_ascii_lowercase();
            if !clean.is_empty() && clean.len() <= 32 {
                *cat_counts.entry(clean).or_insert(0) += 1;
            }
        }
        if let Some(cond) = p.condition.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            *cond_counts.entry(cond.to_ascii_lowercase()).or_insert(0) += 1;
        }
    }

    let mut categories: Vec<(String, usize)> = cat_counts.into_iter().collect();
    categories.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    categories.truncate(24);

    let mut conditions: Vec<(String, usize)> = cond_counts.into_iter().collect();
    conditions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    CatalogFacets {
        categories,
        conditions,
        physical_count,
        digital_count,
        in_stock_count,
        geolocated_count,
        merchant_count: merchants.len(),
    }
}

/// Filter products based on filter state.
#[allow(dead_code)]
pub fn filter_products(products: &[Product], filters: &ShopFilterState) -> Vec<Product> {
    filter_products_with_wot::<fn(&str) -> bool>(products, filters, None)
}

/// Filter products with an optional Web of Trust predicate (`is_trusted_pubkey`).
pub fn filter_products_with_wot<F>(
    products: &[Product],
    filters: &ShopFilterState,
    wot_predicate: Option<F>,
) -> Vec<Product>
where
    F: Fn(&str) -> bool,
{
    let precision = if filters.geohash_precision == 0 {
        4
    } else {
        filters.geohash_precision
    };

    products
        .iter()
        .filter(|product| {
            if filters.wot_only
                && let Some(ref pred) = wot_predicate
                && !pred(&product.pubkey)
            {
                return false;
            }
            if let Some(price_sats) = product.price.to_sats() {
                if let Some(min) = filters.min_price_sats
                    && price_sats < min
                {
                    return false;
                }
                if let Some(max) = filters.max_price_sats
                    && price_sats > max
                {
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
                && &product.format != format
            {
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
                && !product.pubkey.eq_ignore_ascii_case(pubkey)
            {
                return false;
            }
            if let Some(collection) = &filters.collection
                && !product.collections.contains(collection)
            {
                return false;
            }
            if filters.in_stock_only && (!product.is_in_stock() || product.is_sold()) {
                return false;
            }
            if let Some(ref cond) = filters.condition {
                let matches = product
                    .condition
                    .as_deref()
                    .map(|c| c.eq_ignore_ascii_case(cond))
                    .unwrap_or(false);
                if !matches {
                    return false;
                }
            }
            if let Some(ref gh_prefix) = filters.geohash_prefix
                && !gh_prefix.trim().is_empty()
                && !geohash_matches_with_neighbors(
                    product.geohash.as_deref(),
                    gh_prefix,
                    precision,
                )
            {
                return false;
            }
            if filters.reviewed_only && get_product_reviews(&product.coordinate).is_empty() {
                return false;
            }
            if let Some(query) = &filters.search_query {
                let query_lower = query.trim().to_lowercase();
                if !query_lower.is_empty() {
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
                    let matches_location = product
                        .location
                        .as_ref()
                        .map(|l| l.to_lowercase().contains(&query_lower))
                        .unwrap_or(false);
                    if !matches_title
                        && !matches_description
                        && !matches_summary
                        && !matches_category
                        && !matches_location
                    {
                        return false;
                    }
                }
            }
            true
        })
        .cloned()
        .collect()
}

/// A grouped Product Family for browse grids (collapses sibling variations into
/// one clean card showing `"From $X · N options"` while preserving all variants).
#[derive(Clone, Debug, PartialEq)]
pub struct ProductFamilyGroup {
    pub family_key: String,
    pub primary: Product,
    pub variants: Vec<Product>,
    pub axes: Vec<VariationAxis>,
}

impl ProductFamilyGroup {
    pub fn variant_count(&self) -> usize {
        self.variants.len()
    }

    #[allow(dead_code)]
    pub fn has_multiple_variants(&self) -> bool {
        self.variants.len() > 1
    }

    pub fn has_price_range(&self) -> bool {
        if self.variants.len() <= 1 {
            return false;
        }
        let first_currency = &self.primary.price.currency;
        let first_amt = self.primary.price.amount;
        self.variants.iter().any(|v| {
            v.price.currency.eq_ignore_ascii_case(first_currency)
                && (v.price.amount - first_amt).abs() > 0.000_000_1
        })
    }

    /// Lowest-priced variant in the family (used for `"From ..."` display).
    pub fn lowest_price_variant(&self) -> &Product {
        self.variants
            .iter()
            .min_by(|a, b| {
                let sa = a.price.to_sats().unwrap_or(u64::MAX);
                let sb = b.price.to_sats().unwrap_or(u64::MAX);
                sa.cmp(&sb).then_with(|| {
                    a.price
                        .amount
                        .partial_cmp(&b.price.amount)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            })
            .unwrap_or(&self.primary)
    }
}

/// Collapse sibling variations of the same merchant's product family into
/// unified `ProductFamilyGroup` entries, preserving list order.
pub fn group_products_into_families(products: Vec<Product>) -> Vec<ProductFamilyGroup> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, Vec<Product>> = HashMap::new();

    for product in products {
        let specs: Vec<(String, String)> = product
            .specs
            .iter()
            .map(|s| (s.key.clone(), s.value.clone()))
            .collect();
        let is_var = matches!(
            product.product_type,
            ProductType::Variable | ProductType::Variation
        );
        let key = resolve_family_key(
            &product.pubkey,
            &product.coordinate,
            product.parent_product.as_deref(),
            &specs,
            is_var,
        )
        .unwrap_or_else(|| product.coordinate.clone());

        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(product);
    }

    order
        .into_iter()
        .filter_map(|key| {
            let mut variants = groups.remove(&key)?;
            // Prefer the parent Variable listing (or the first in-stock listing with an image) as primary.
            variants.sort_by_key(|p| {
                (
                    p.product_type != ProductType::Variable,
                    !p.is_in_stock() || p.is_sold(),
                    p.images.is_empty(),
                    std::cmp::Reverse(p.created_at),
                )
            });
            let primary = variants.first()?.clone();
            let member_attrs: Vec<BTreeMap<String, String>> = variants
                .iter()
                .map(|p| {
                    let specs: Vec<(String, String)> = p
                        .specs
                        .iter()
                        .map(|s| (s.key.clone(), s.value.clone()))
                        .collect();
                    extract_variation_attributes(&specs)
                })
                .collect();
            let axes = compute_variation_axes(&member_attrs);
            Some(ProductFamilyGroup {
                family_key: key,
                primary,
                variants,
                axes,
            })
        })
        .collect()
}

/// Find sibling variants belonging to the same family as `target` within `catalog`.
pub fn find_family_variants(target: &Product, catalog: &[Product]) -> Vec<Product> {
    let target_specs: Vec<(String, String)> = target
        .specs
        .iter()
        .map(|s| (s.key.clone(), s.value.clone()))
        .collect();
    let is_var = matches!(
        target.product_type,
        ProductType::Variable | ProductType::Variation
    );
    let Some(target_key) = resolve_family_key(
        &target.pubkey,
        &target.coordinate,
        target.parent_product.as_deref(),
        &target_specs,
        is_var,
    ) else {
        return vec![target.clone()];
    };

    let mut siblings: Vec<Product> = catalog
        .iter()
        .filter(|p| {
            if !p.pubkey.eq_ignore_ascii_case(&target.pubkey) {
                return false;
            }
            let specs: Vec<(String, String)> = p
                .specs
                .iter()
                .map(|s| (s.key.clone(), s.value.clone()))
                .collect();
            let p_var = matches!(
                p.product_type,
                ProductType::Variable | ProductType::Variation
            );
            resolve_family_key(
                &p.pubkey,
                &p.coordinate,
                p.parent_product.as_deref(),
                &specs,
                p_var,
            )
            .as_deref()
                == Some(target_key.as_str())
        })
        .cloned()
        .collect();

    if !siblings.iter().any(|p| p.coordinate == target.coordinate) {
        siblings.push(target.clone());
    }
    siblings
}

/// Sort options for products.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProductSortBy {
    #[default]
    FreshDiverse,
    TrustedSellers,
    Newest,
    Oldest,
    PriceLow,
    PriceHigh,
    Rating,
    Title,
}

impl ProductSortBy {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            ProductSortBy::FreshDiverse => "Fresh & Diverse",
            ProductSortBy::TrustedSellers => "Trusted Sellers (WoT)",
            ProductSortBy::Newest => "Newest First",
            ProductSortBy::Oldest => "Oldest First",
            ProductSortBy::PriceLow => "Price: Low to High",
            ProductSortBy::PriceHigh => "Price: High to Low",
            ProductSortBy::Rating => "Highest Rated",
            ProductSortBy::Title => "Alphabetical",
        }
    }
}

/// Sort products.
pub fn sort_products(products: &mut Vec<Product>, sort_by: ProductSortBy) {
    match sort_by {
        ProductSortBy::FreshDiverse => {
            products.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            let taken = std::mem::take(products);
            *products = interleave_by_merchant(taken, 2, |p| p.pubkey.clone());
        }
        ProductSortBy::Newest | ProductSortBy::TrustedSellers => {
            products.sort_by_key(|b| std::cmp::Reverse(b.created_at));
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

/// Sort products with optional Brainstorm / WoT trusted-seller rank order.
pub fn sort_products_with_trust(
    products: &mut Vec<Product>,
    sort_by: ProductSortBy,
    trusted_ranks: &HashMap<String, usize>,
) {
    match sort_by {
        ProductSortBy::TrustedSellers => {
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
        }
        ProductSortBy::FreshDiverse => {
            // Prioritize trusted merchants subtly while keeping merchant diversity fair.
            products.sort_by(|a, b| {
                let a_trusted = trusted_ranks.contains_key(&a.pubkey.to_ascii_lowercase());
                let b_trusted = trusted_ranks.contains_key(&b.pubkey.to_ascii_lowercase());
                b_trusted
                    .cmp(&a_trusted)
                    .then_with(|| b.created_at.cmp(&a.created_at))
            });
            let taken = std::mem::take(products);
            *products = interleave_by_merchant(taken, 2, |p| p.pubkey.clone());
        }
        other => sort_products(products, other),
    }
}

/// Build filter for fetching products by author (merchant).
pub fn products_filter_by_author(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .author(pubkey)
        .limit(limit)
}

/// Build filter for fetching a specific product by coordinate.
pub fn product_filter_by_coordinate(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_PRODUCT))
        .author(pubkey)
        .identifier(identifier)
}

/// Build filter for fetching reviews for a product.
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
            stock: None,
            specs: Vec::new(),
            shipping_options: Vec::new(),
            collections: Vec::new(),
            parent_product: None,
            location: None,
            geohash: None,
            weight: None,
            dimensions: None,
            condition: None,
            download_url: None,
            license_key: None,
            content_hash: None,
            file_size: None,
            file_type: None,
            published_at: None,
            created_at,
            status: None,
        }
    }

    #[test]
    fn sort_trusted_sellers_orders_ranked_first() {
        let mut products = vec![
            sample_product("unranked", "cccc", 300),
            sample_product("second", "bbbb", 100),
            sample_product("first", "aaaa", 50),
        ];
        let mut ranks = HashMap::new();
        ranks.insert("aaaa".to_string(), 0);
        ranks.insert("bbbb".to_string(), 1);
        sort_products_with_trust(&mut products, ProductSortBy::TrustedSellers, &ranks);
        let ids: Vec<&str> = products.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(ids, vec!["first", "second", "unranked"]);
    }

    #[test]
    fn fresh_diverse_interleaves_merchants() {
        let mut products = vec![
            sample_product("a1", "m1", 500),
            sample_product("a2", "m1", 490),
            sample_product("a3", "m1", 480),
            sample_product("b1", "m2", 470),
        ];
        sort_products(&mut products, ProductSortBy::FreshDiverse);
        let ids: Vec<&str> = products.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(ids, vec!["a1", "a2", "b1", "a3"]);
    }
}
