//! Product filtering, dynamic facets, product-family grouping, and sorting
//! for the shop store.

use nostrblue_protocol::CompactSortExt;
use super::*;
use nostrblue_protocol::nip99_commerce::{
    compute_variation_axes, extract_variation_attributes, geohash_matches_with_neighbors,
    interleave_by_merchant, resolve_family_key, VariationAxis,
};
use std::collections::BTreeMap;

/// Settlement / pricing asset filter facet (`Section 3.14a`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShopAssetFilter {
    #[default]
    All,
    Btc,
    Bch,
    Xsl,
    Fiat,
}

impl ShopAssetFilter {
    pub fn matches_price(self, price: &crate::utils::nip99::ProductPrice) -> bool {
        match self {
            Self::All => true,
            Self::Btc => !price.is_bch() && !price.is_scruple() && !price.is_fiat(),
            Self::Bch => price.is_bch(),
            Self::Xsl => price.is_scruple(),
            Self::Fiat => price.is_fiat(),
        }
    }
}

/// Cached FX rate snapshot (`USD per 1 BTC`, `USD per 1 BCH`, optional `USD per 1 XSL`)
/// used for cross-asset price range filtering and sorting (`Section 3.14a`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShopPriceFxSnapshot {
    pub btc_usd: Option<f64>,
    pub bch_usd: Option<f64>,
    pub xsl_usd: Option<f64>,
}

impl ShopPriceFxSnapshot {
    pub fn from_cached_rates() -> Self {
        if dioxus::core::Runtime::try_current().is_none() {
            return Self::default();
        }
        Self {
            btc_usd: crate::services::btc_price::get_btc_price("USD"),
            bch_usd: crate::services::btc_price::get_bch_price("USD"),
            xsl_usd: None,
        }
    }
}

/// Convert a product price across BTC, Fiat, BCH, and Scruple (XSL) into BTC satoshi
/// equivalents using cached FX rates when available (`Section 3.14a`).
pub fn product_price_in_sats_with_fx(
    price: &crate::utils::nip99::ProductPrice,
    fx: &ShopPriceFxSnapshot,
) -> Option<u64> {
    if !price.amount.is_finite() || price.amount < 0.0 {
        return None;
    }
    let max_sats = nostrblue_protocol::nip99_commerce::MAX_SAFE_MINOR_UNITS as f64;
    if price.is_bch() {
        let bch_sats = price.to_bch_sats()?;
        let bch_usd = fx.bch_usd.filter(|&v| v > 0.0 && v.is_finite())?;
        let btc_usd = fx.btc_usd.filter(|&v| v > 0.0 && v.is_finite())?;
        let eq = (bch_sats as f64) * (bch_usd / btc_usd);
        if !eq.is_finite() || eq < 0.0 || eq > max_sats {
            return None;
        }
        return Some(eq.round() as u64);
    }
    if price.is_scruple() {
        let grains = price.to_grains()?;
        let xsl_usd = fx.xsl_usd.filter(|&v| v > 0.0 && v.is_finite())?;
        let btc_usd = fx.btc_usd.filter(|&v| v > 0.0 && v.is_finite())?;
        let eq = (grains as f64) * (xsl_usd / btc_usd);
        if !eq.is_finite() || eq < 0.0 || eq > max_sats {
            return None;
        }
        return Some(eq.round() as u64);
    }
    if !price.is_fiat() {
        return price.to_sats();
    }
    if price.currency.eq_ignore_ascii_case("usd")
        && let Some(btc_usd) = fx.btc_usd.filter(|&v| v > 0.0 && v.is_finite())
    {
        let eq = (price.amount / btc_usd) * 100_000_000.0;
        if eq.is_finite() && eq >= 0.0 && eq <= max_sats {
            return Some(eq.round() as u64);
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        return price.to_sats();
    }
    None
}

fn price_native_sort_parts(price: &crate::utils::nip99::ProductPrice) -> (u8, u64) {
    if price.is_bch() {
        (1u8, price.to_bch_sats().unwrap_or(u64::MAX))
    } else if price.is_scruple() {
        (2u8, price.to_grains().unwrap_or(u64::MAX))
    } else if !price.is_fiat() {
        (0u8, price.to_sats().unwrap_or(u64::MAX))
    } else {
        let cents = if price.amount.is_finite() && price.amount >= 0.0 {
            (price.amount * 100.0).round() as u64
        } else {
            u64::MAX
        };
        (3u8, cents)
    }
}

/// Filter state for client-side faceted filtering.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShopFilterState {
    /// Filter by category tag
    pub category: Option<String>,
    /// Minimum price in sats (or native minor units when filtered to BCH/XSL)
    pub min_price_sats: Option<u64>,
    /// Maximum price in sats (or native minor units when filtered to BCH/XSL)
    pub max_price_sats: Option<u64>,
    /// Filter by settlement / pricing asset (`All / BTC / BCH / XSL / Fiat`)
    pub asset: Option<ShopAssetFilter>,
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
    #[allow(dead_code)]
    pub fn active_filter_count(&self) -> usize {
        let mut count = 0;
        if self.category.is_some() {
            count += 1;
        }
        if self.min_price_sats.is_some() || self.max_price_sats.is_some() {
            count += 1;
        }
        if self.asset.is_some_and(|a| a != ShopAssetFilter::All) {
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
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.category.is_none()
            && self.min_price_sats.is_none()
            && self.max_price_sats.is_none()
            && self.asset.is_none_or(|a| a == ShopAssetFilter::All)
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

/// Count browse-visible, top-level merchant listings — excluding
/// `ProductType::Variation` child listings (so variation children aren't double-counted)
/// as well as hidden/unlisted/sold/inactive/deleted listings (`CM-READ-09`).
pub fn count_merchant_top_level_listings(products: &[Product]) -> usize {
    products
        .iter()
        .filter(|p| p.is_visible() && p.product_type != ProductType::Variation)
        .count()
}

/// Returns `true` iff `product` can be added directly to the cart and checked out.
///
/// `ProductType::Variable` parent listings are container/umbrella listings that
/// require selecting a concrete `ProductType::Variation` child and are NEVER
/// directly purchasable.
pub fn is_product_directly_purchasable(product: &Product) -> bool {
    product.product_type != ProductType::Variable && product.is_purchasable()
}

/// Return concrete `ProductType::Variation` children belonging to `target`'s family
/// within `catalog` (excluding any `ProductType::Variable` parent container).
pub fn concrete_family_variations(target: &Product, catalog: &[Product]) -> Vec<Product> {
    find_family_variants(target, catalog)
        .into_iter()
        .filter(|p| p.product_type == ProductType::Variation)
        .collect()
}

/// Check whether `product` is in stock within `catalog`.
///
/// - Concrete listings (`Simple` / `Variation`): must be directly purchasable, not
///   sold, and have `stock > 0` (or `None` unlimited).
/// - `ProductType::Variable` parent listings: NEVER treat the parent's `stock: None`
///   as directly purchasable unlimited stock; a variable parent is in stock iff at
///   least one concrete `ProductType::Variation` child in `catalog` is visible,
///   directly purchasable, and in stock.
pub fn is_product_in_stock_in_catalog(product: &Product, catalog: &[Product]) -> bool {
    if product.product_type == ProductType::Variable {
        if product.is_sold() || !product.is_visible() {
            return false;
        }
        let parent_norm = super::normalize_shop_coord(&product.coordinate);
        return concrete_family_variations(product, catalog)
            .into_iter()
            .any(|child| {
                super::normalize_shop_coord(&child.coordinate) != parent_norm
                    && child.is_visible()
                    && is_product_directly_purchasable(&child)
                    && child.is_in_stock()
                    && !child.is_sold()
            });
    }
    is_product_directly_purchasable(product) && product.is_in_stock() && !product.is_sold()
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
        if is_product_in_stock_in_catalog(p, products) {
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
    categories.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    categories.truncate(24);

    let mut conditions: Vec<(String, usize)> = cond_counts.into_iter().collect();
    conditions.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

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

/// Filter products with an optional Web of Trust predicate (`is_trusted_pubkey`).
pub fn filter_products_with_wot<F>(
    products: &[Product],
    filters: &ShopFilterState,
    wot_predicate: Option<F>,
) -> Vec<Product>
where
    F: Fn(&str) -> bool,
{
    let fx = ShopPriceFxSnapshot::from_cached_rates();
    filter_products_with_wot_and_fx(products, filters, wot_predicate, &fx)
}

/// Filter products with explicit FX rates (`Section 3.14a`) so BCH and Scruple (XSL)
/// listings convert via FX when available and are never silently dropped when unquoted.
pub fn filter_products_with_wot_and_fx<F>(
    products: &[Product],
    filters: &ShopFilterState,
    wot_predicate: Option<F>,
    fx: &ShopPriceFxSnapshot,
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
            if let Some(asset_filter) = filters.asset
                && !asset_filter.matches_price(&product.price)
            {
                return false;
            }
            if filters.min_price_sats.is_some() || filters.max_price_sats.is_some() {
                let comparable = match filters.asset {
                    Some(ShopAssetFilter::Bch) => product.price.to_bch_sats(),
                    Some(ShopAssetFilter::Xsl) => product.price.to_grains(),
                    _ => product_price_in_sats_with_fx(&product.price, fx),
                };
                if let Some(price_val) = comparable {
                    if let Some(min) = filters.min_price_sats
                        && price_val < min
                    {
                        return false;
                    }
                    if let Some(max) = filters.max_price_sats
                        && price_val > max
                    {
                        return false;
                    }
                } else if !product.price.is_bch() && !product.price.is_scruple() {
                    return false;
                }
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
            if filters.in_stock_only && !is_product_in_stock_in_catalog(product, products) {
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

    /// Concrete `ProductType::Variation` members (excludes non-purchasable `Variable` parent).
    pub fn concrete_variations(&self) -> Vec<&Product> {
        self.variants
            .iter()
            .filter(|v| v.product_type == ProductType::Variation)
            .collect()
    }

    /// True if at least one member of this family is directly purchasable and in stock.
    pub fn has_purchasable_variation(&self) -> bool {
        self.variants
            .iter()
            .any(|v| is_product_directly_purchasable(v) && v.is_in_stock() && !v.is_sold())
    }

    /// Lowest-priced variant in the family (used for `"From ..."` display).
    /// Prefers concrete purchasable variations over a non-purchasable `Variable` parent
    /// when concrete variations exist.
    pub fn lowest_price_variant(&self) -> &Product {
        let fx = ShopPriceFxSnapshot::from_cached_rates();
        let price_cmp = |a: &&Product, b: &&Product| {
            let ka = product_price_in_sats_with_fx(&a.price, &fx)
                .map(|s| (0u8, s, 0u8, 0u64))
                .unwrap_or_else(|| {
                    let (rank, minor) = price_native_sort_parts(&a.price);
                    (1u8, u64::MAX, rank, minor)
                });
            let kb = product_price_in_sats_with_fx(&b.price, &fx)
                .map(|s| (0u8, s, 0u8, 0u64))
                .unwrap_or_else(|| {
                    let (rank, minor) = price_native_sort_parts(&b.price);
                    (1u8, u64::MAX, rank, minor)
                });
            ka.cmp(&kb).then_with(|| {
                a.price
                    .amount
                    .partial_cmp(&b.price.amount)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        };
        let purchasable_concrete = self
            .variants
            .iter()
            .filter(|v| is_product_directly_purchasable(v) && v.is_in_stock() && !v.is_sold())
            .min_by(price_cmp);
        if let Some(best) = purchasable_concrete {
            return best;
        }
        let any_concrete = self
            .variants
            .iter()
            .filter(|v| v.product_type != ProductType::Variable)
            .min_by(price_cmp);
        any_concrete
            .or_else(|| self.variants.iter().min_by(price_cmp))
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
            variants.sort_compact_by_key(|p| {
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProductSortBy {
    #[default]
    FreshDiverse,
    TrustedSellers,
    Newest,
    PriceLow,
    PriceHigh,
    Rating,
}

/// Sort products.
pub fn sort_products(products: &mut Vec<Product>, sort_by: ProductSortBy) {
    let fx = ShopPriceFxSnapshot::from_cached_rates();
    sort_products_with_fx(products, sort_by, &fx);
}

/// Sort products with explicit cross-asset FX rates (`Section 3.14a`).
///
/// For `PriceLow` / `PriceHigh`, converts BTC, Fiat, BCH, and Scruple (XSL) listings
/// to BTC satoshi equivalents when FX rates exist, and deterministically orders any
/// unquoted BCH/XSL listings by their native minor units after comparable listings.
pub fn sort_products_with_fx(
    products: &mut Vec<Product>,
    sort_by: ProductSortBy,
    fx: &ShopPriceFxSnapshot,
) {
    match sort_by {
        ProductSortBy::FreshDiverse => {
            products.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            let taken = std::mem::take(products);
            *products = interleave_by_merchant(taken, 2, |p| p.pubkey.clone());
        }
        ProductSortBy::Newest | ProductSortBy::TrustedSellers => {
            products.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
        }
        ProductSortBy::PriceLow => products.sort_compact_by(|a, b| {
            let (a_rank, a_native) = price_native_sort_parts(&a.price);
            let (b_rank, b_native) = price_native_sort_parts(&b.price);
            let ka = match product_price_in_sats_with_fx(&a.price, fx) {
                Some(eq) => (0u8, eq, a_rank, a_native),
                None => (1u8, 0u64, a_rank, a_native),
            };
            let kb = match product_price_in_sats_with_fx(&b.price, fx) {
                Some(eq) => (0u8, eq, b_rank, b_native),
                None => (1u8, 0u64, b_rank, b_native),
            };
            ka.cmp(&kb).then_with(|| b.created_at.cmp(&a.created_at))
        }),
        ProductSortBy::PriceHigh => products.sort_compact_by(|a, b| {
            let (a_rank, a_native) = price_native_sort_parts(&a.price);
            let (b_rank, b_native) = price_native_sort_parts(&b.price);
            let ka = match product_price_in_sats_with_fx(&a.price, fx) {
                Some(eq) => (0u8, std::cmp::Reverse(eq), a_rank, std::cmp::Reverse(a_native)),
                None => (1u8, std::cmp::Reverse(0u64), a_rank, std::cmp::Reverse(a_native)),
            };
            let kb = match product_price_in_sats_with_fx(&b.price, fx) {
                Some(eq) => (0u8, std::cmp::Reverse(eq), b_rank, std::cmp::Reverse(b_native)),
                None => (1u8, std::cmp::Reverse(0u64), b_rank, std::cmp::Reverse(b_native)),
            };
            ka.cmp(&kb).then_with(|| b.created_at.cmp(&a.created_at))
        }),
        ProductSortBy::Rating => {
            products.sort_by_cached_key(|p| {
                let rating = get_product_average_rating(&p.coordinate).unwrap_or(0.0);
                std::cmp::Reverse(rating.to_bits())
            });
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
            products.sort_compact_by(|a, b| {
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
            products.sort_compact_by(|a, b| {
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
            ..Default::default()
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

    #[test]
    fn variable_parent_is_never_directly_purchasable_and_derives_stock_from_children() {
        let mpk = "1".repeat(64);
        let mut parent = sample_product("shirt", &mpk, 500);
        parent.product_type = ProductType::Variable;
        parent.stock = None;

        assert!(!is_product_directly_purchasable(&parent));
        assert!(!is_product_in_stock_in_catalog(&parent, std::slice::from_ref(&parent)));

        // Out-of-stock variation child keeps parent out of stock.
        let mut child_oos = sample_product("shirt-s", &mpk, 490);
        child_oos.product_type = ProductType::Variation;
        child_oos.parent_product = Some(parent.coordinate.clone());
        child_oos.stock = Some(0);
        let catalog_oos = vec![parent.clone(), child_oos.clone()];
        assert!(!is_product_in_stock_in_catalog(&parent, &catalog_oos));
        assert_eq!(compute_catalog_facets(&catalog_oos).in_stock_count, 0);
        let filtered_oos = filter_products_with_wot(
            &catalog_oos,
            &ShopFilterState {
                in_stock_only: true,
                ..Default::default()
            },
            Option::<fn(&str) -> bool>::None,
        );
        assert!(filtered_oos.is_empty());

        // Adding an in-stock concrete variation child makes both child and parent in-stock.
        let mut child_in_stock = sample_product("shirt-m", &mpk, 480);
        child_in_stock.product_type = ProductType::Variation;
        child_in_stock.parent_product = Some(parent.coordinate.clone());
        child_in_stock.stock = Some(5);
        child_in_stock.price = ProductPrice::new(2500.0, "sats");
        let catalog_ok = vec![parent.clone(), child_oos, child_in_stock.clone()];
        assert!(is_product_directly_purchasable(&child_in_stock));
        assert!(is_product_in_stock_in_catalog(&parent, &catalog_ok));
        assert_eq!(compute_catalog_facets(&catalog_ok).in_stock_count, 2);

        // Family grouping picks the concrete purchasable variation for `lowest_price_variant`.
        let groups = group_products_into_families(catalog_ok);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].lowest_price_variant().d_tag, "shirt-m");
        assert!(groups[0].has_purchasable_variation());
    }

    #[test]
    fn count_merchant_top_level_listings_excludes_variations_and_hidden_or_inactive() {
        let mpk = "2".repeat(64);
        let simple = sample_product("mug", &mpk, 500);
        let mut variable = sample_product("shirt", &mpk, 490);
        variable.product_type = ProductType::Variable;

        let mut var_child_1 = sample_product("shirt-s", &mpk, 480);
        var_child_1.product_type = ProductType::Variation;
        var_child_1.parent_product = Some(variable.coordinate.clone());

        let mut var_child_2 = sample_product("shirt-m", &mpk, 470);
        var_child_2.product_type = ProductType::Variation;
        var_child_2.parent_product = Some(variable.coordinate.clone());

        let mut hidden = sample_product("draft", &mpk, 460);
        hidden.visibility = ProductVisibility::Hidden;

        let mut sold = sample_product("sold-item", &mpk, 450);
        sold.status = Some("sold".into());

        let mut inactive = sample_product("paused-item", &mpk, 440);
        inactive.status = Some("inactive".into());

        let catalog = vec![
            simple,
            variable,
            var_child_1,
            var_child_2,
            hidden,
            sold,
            inactive,
        ];
        // Only the visible Simple product + visible Variable parent count (2, NOT 7 or 4).
        assert_eq!(count_merchant_top_level_listings(&catalog), 2);
    }

    #[test]
    fn section_3_14a_multi_asset_price_filter_sort_and_asset_facet() {
        let mpk = "3".repeat(64);
        let mut p_btc_low = sample_product("btc-low", &mpk, 100);
        p_btc_low.price = ProductPrice::new(10_000.0, "sats"); // $10 at $100k/BTC

        let mut p_btc_high = sample_product("btc-high", &mpk, 101);
        p_btc_high.price = ProductPrice::new(100_000.0, "sats"); // $100 at $100k/BTC

        let mut p_fiat = sample_product("fiat-mid", &mpk, 102);
        p_fiat.price = ProductPrice::new(50.0, "USD"); // 50,000 sats at $100k/BTC

        let mut p_bch = sample_product("bch-mid", &mpk, 103);
        p_bch.price = ProductPrice::new(0.1, "BCH"); // $40 at $400/BCH -> 40,000 sats at $100k/BTC

        let mut p_xsl = sample_product("xsl-item", &mpk, 104);
        p_xsl.price = ProductPrice::new(2.0, "XSL"); // 200,000,000 grains; unquoted when xsl_usd=None

        let catalog = vec![
            p_btc_low.clone(),
            p_btc_high.clone(),
            p_fiat.clone(),
            p_bch.clone(),
            p_xsl.clone(),
        ];

        // 1. With FX rates (BTC=$100k, BCH=$400, XSL unquoted):
        //    - BCH converts to 40,000 sats and matches [20_000, 60_000] alongside $50 Fiat (50,000 sats).
        //    - Unquoted XSL is NOT silently dropped under `All`.
        let fx = ShopPriceFxSnapshot {
            btc_usd: Some(100_000.0),
            bch_usd: Some(400.0),
            xsl_usd: None,
        };
        let ranged = filter_products_with_wot_and_fx(
            &catalog,
            &ShopFilterState {
                min_price_sats: Some(20_000),
                max_price_sats: Some(60_000),
                ..Default::default()
            },
            Option::<fn(&str) -> bool>::None,
            &fx,
        );
        let ranged_ids: Vec<&str> = ranged.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(ranged_ids, vec!["fiat-mid", "bch-mid", "xsl-item"]);

        // 2. PriceLow interleaves BCH (40k) and Fiat (50k) accurately between BTC (10k) and BTC (100k),
        //    with unquoted XSL placed deterministically after comparable items.
        let mut sorted_low = catalog.clone();
        sort_products_with_fx(&mut sorted_low, ProductSortBy::PriceLow, &fx);
        let low_ids: Vec<&str> = sorted_low.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(
            low_ids,
            vec!["btc-low", "bch-mid", "fiat-mid", "btc-high", "xsl-item"]
        );

        // 3. PriceHigh orders comparable items High->Low and keeps unquoted XSL deterministic.
        let mut sorted_high = catalog.clone();
        sort_products_with_fx(&mut sorted_high, ProductSortBy::PriceHigh, &fx);
        let high_ids: Vec<&str> = sorted_high.iter().map(|p| p.d_tag.as_str()).collect();
        assert_eq!(
            high_ids,
            vec!["btc-high", "fiat-mid", "bch-mid", "btc-low", "xsl-item"]
        );

        // 4. Explicit asset facet filters cleanly across BTC, BCH, XSL, Fiat.
        for (asset, expected) in [
            (ShopAssetFilter::Btc, vec!["btc-low", "btc-high"]),
            (ShopAssetFilter::Bch, vec!["bch-mid"]),
            (ShopAssetFilter::Xsl, vec!["xsl-item"]),
            (ShopAssetFilter::Fiat, vec!["fiat-mid"]),
        ] {
            let out = filter_products_with_wot_and_fx(
                &catalog,
                &ShopFilterState {
                    asset: Some(asset),
                    ..Default::default()
                },
                Option::<fn(&str) -> bool>::None,
                &fx,
            );
            let ids: Vec<&str> = out.iter().map(|p| p.d_tag.as_str()).collect();
            assert_eq!(ids, expected, "asset facet {asset:?}");
        }

        // 5. Offline (no FX rates): unquoted BCH/XSL are preserved when filtering by sat range under All,
        //    and when filtered to XSL explicitly, min/max applies in native grains.
        let offline_fx = ShopPriceFxSnapshot::default();
        let xsl_native = filter_products_with_wot_and_fx(
            &catalog,
            &ShopFilterState {
                asset: Some(ShopAssetFilter::Xsl),
                min_price_sats: Some(100_000_000),
                max_price_sats: Some(300_000_000),
                ..Default::default()
            },
            Option::<fn(&str) -> bool>::None,
            &offline_fx,
        );
        assert_eq!(xsl_native.len(), 1);
        assert_eq!(xsl_native[0].d_tag, "xsl-item");
    }
}
