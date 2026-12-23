pub mod shopify;
pub mod shopify_catalog;
pub mod woocommerce;
pub mod woocommerce_catalog;

/// How much of a shop's error reply is kept in our own error text.
const ERROR_BODY_BYTES: usize = 500;
