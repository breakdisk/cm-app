//! Production [`DomainTxtLookup`]: a hickory stub resolver using the host's
//! resolver configuration (`/etc/resolv.conf`).

use async_trait::async_trait;
use hickory_resolver::proto::rr::RData;
use hickory_resolver::TokioResolver;

use crate::application::services::domain_verification::DomainTxtLookup;

pub struct SystemTxtLookup {
    /// `None` when the host has no usable resolver config. Verification then
    /// reports a lookup failure; the rest of the service still boots.
    resolver: Option<TokioResolver>,
}

impl SystemTxtLookup {
    pub fn from_system_conf() -> Self {
        let resolver = match TokioResolver::builder_tokio().and_then(|b| b.build()) {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(error = %e, "omnideliv: no system DNS config -- domain verification disabled");
                None
            }
        };
        Self { resolver }
    }
}

#[async_trait]
impl DomainTxtLookup for SystemTxtLookup {
    async fn txt(&self, name: &str) -> anyhow::Result<Vec<String>> {
        let resolver = self
            .resolver
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no DNS resolver configured"))?;
        match resolver.txt_lookup(name).await {
            Ok(lookup) => Ok(lookup
                .answers()
                .iter()
                .filter_map(|record| match &record.data {
                    RData::TXT(txt) => Some(txt),
                    _ => None,
                })
                .map(|txt| {
                    // One TXT record may be split into several <=255-byte
                    // strings; they are one logical value.
                    txt.txt_data
                        .iter()
                        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                        .collect::<String>()
                })
                .collect()),
            // NXDOMAIN / NODATA is "not published yet", not a failure.
            Err(e) if e.is_no_records_found() => Ok(Vec::new()),
            Err(e) => Err(anyhow::anyhow!("{e}")),
        }
    }
}
