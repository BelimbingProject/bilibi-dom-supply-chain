//! Packing list PDF download backed by Base Templates and Base Artifacts.
use crate::contributions::VIEW;
use crate::display_names::{resolve_customers, resolve_locations};
use crate::packing_layout::{CONTRACT, KEY};
use crate::picking_contributions::PACKING_LISTS_PATH;
use crate::{PackingList, PackingPackage, PackingStatus, Warehouse};
use bilibi_agent_api::Registry;
use bilibi_artifacts::{Artifacts, Operation, Owner, PdfOptions, Reference};
use bilibi_branding::Branding;
use bilibi_database::{Error, Result};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_templates::{CompiledPrint, Origin, PrintFacts, PrintValue, Templates};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use jiff::civil::Date;
use std::sync::Arc;

pub(crate) const SERVICE: &str = "supply_chain/warehouse.packing-print";

pub(crate) struct PackingPrint {
    warehouse: Arc<Warehouse>,
    artifacts: Arc<Artifacts>,
    templates: Arc<Templates>,
    branding: Arc<Branding>,
    settings: Arc<Settings>,
    registry: Arc<Registry>,
}

impl PackingPrint {
    pub fn new(
        warehouse: Arc<Warehouse>,
        artifacts: Arc<Artifacts>,
        templates: Arc<Templates>,
        branding: Arc<Branding>,
        settings: Arc<Settings>,
        registry: Arc<Registry>,
    ) -> Self {
        Self {
            warehouse,
            artifacts,
            templates,
            branding,
            settings,
            registry,
        }
    }
}

fn ref_id(reference: Option<&Reference>) -> Result<i64> {
    reference
        .filter(|r| r.kind == "packing-list")
        .and_then(|r| r.subject.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

impl Owner for PackingPrint {
    fn owner_id(&self) -> &'static str {
        crate::MODULE
    }

    fn authorize<'a>(
        &'a self,
        c: &'a dyn bilibi_tenancy::ReadClient,
        s: &'a Scope,
        company: OrganisationId,
        operation: Operation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if !matches!(operation, Operation::Create | Operation::Read) {
                return Err(Error::Forbidden);
            }
            bilibi_company::authorize_work_target(c, s, company.get(), VIEW).await?;
            let id = ref_id(reference)?;
            c.query_opt(
                "SELECT id FROM supply_chain_warehouse_packing_lists \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&s.tenant(), &company.get(), &id],
            )
            .await?
            .ok_or(Error::NotFound)?;
            Ok(())
        })
    }
}

fn format_weights(pkg: &PackingPackage) -> Option<String> {
    let unit = pkg.weight_unit.as_deref()?;
    match (pkg.gross_weight, pkg.net_weight) {
        (Some(g), Some(n)) => Some(format!("{g} / {n} {unit}")),
        (Some(g), None) => Some(format!("{g} gross {unit}")),
        (None, Some(n)) => Some(format!("{n} net {unit}")),
        (None, None) => None,
    }
}

fn format_dimensions(pkg: &PackingPackage) -> Option<String> {
    let unit = pkg.dimension_unit.as_deref()?;
    let parts: Vec<String> = [pkg.length, pkg.width, pkg.height]
        .into_iter()
        .flatten()
        .map(|d| d.to_string())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(format!("{} {unit}", parts.join(" x ")))
    }
}

fn document(
    compiled: &CompiledPrint<'_>,
    packing: &PackingList,
    warehouse_name: &str,
    customer_name: Option<&str>,
    packed_date: Option<Date>,
    malay: bool,
    accent: bilibi_ui::Accent,
) -> Result<bilibi_artifacts::InlineDocument> {
    let status = match (malay, packing.status) {
        (false, PackingStatus::Draft) => "Draft",
        (false, PackingStatus::Packed) => "Packed",
        (false, PackingStatus::Cancelled) => "Cancelled",
        (true, PackingStatus::Draft) => "Draf",
        (true, PackingStatus::Packed) => "Dibungkus",
        (true, PackingStatus::Cancelled) => "Dibatalkan",
    };
    let ship_to = match packing.ship_to.as_deref() {
        None | Some("") if malay => "Alamat belum direkodkan",
        None | Some("") => "Address has not been recorded",
        Some(addr) => addr,
    };
    let number = format!("PKG-{}", packing.packing_number);
    let picking_label = format!("PKL-{}", packing.picking_number);
    let package_summary = if malay {
        format!("{} bungkusan", packing.packages.len())
    } else {
        format!("{} package(s)", packing.packages.len())
    };

    // Keep owned strings alive for borrowed PrintValue::Text slices.
    struct RowOwned {
        pkg_no: i64,
        pkg_type: String,
        item: String,
        lot: Option<String>,
        qty: rust_decimal::Decimal,
        unit: String,
        weights: Option<String>,
        dimensions: Option<String>,
    }

    let mut owned_rows = Vec::new();
    for pkg in &packing.packages {
        let mut weights = format_weights(pkg);
        let mut dimensions = format_dimensions(pkg);
        for line in &pkg.lines {
            let item = match line.description.as_deref() {
                Some(desc) if !desc.is_empty() => format!("{} - {desc}", line.item_ref),
                _ => line.item_ref.clone(),
            };
            owned_rows.push(RowOwned {
                pkg_no: i64::from(pkg.package_number),
                pkg_type: pkg.package_type.clone(),
                item,
                lot: line.lot_code.clone(),
                qty: line.quantity,
                unit: line.unit.clone(),
                weights: weights.take(),
                dimensions: dimensions.take(),
            });
        }
    }

    let mut built_rows: Vec<Vec<(&'static str, PrintValue<'_>)>> =
        Vec::with_capacity(owned_rows.len());
    for row in &owned_rows {
        let mut fields = vec![
            ("package", PrintValue::Integer(row.pkg_no)),
            ("package_type", PrintValue::Text(&row.pkg_type)),
            ("item", PrintValue::Text(&row.item)),
            ("quantity", PrintValue::Decimal(row.qty)),
            ("unit", PrintValue::Text(&row.unit)),
        ];
        if let Some(lot) = row.lot.as_deref() {
            fields.push(("lot", PrintValue::Text(lot)));
        }
        if let Some(w) = row.weights.as_deref() {
            fields.push(("weights", PrintValue::Text(w)));
        }
        if let Some(d) = row.dimensions.as_deref() {
            fields.push(("dimensions", PrintValue::Text(d)));
        }
        built_rows.push(fields);
    }
    let rows: Vec<PrintFacts<'_>> = built_rows.iter().map(|f| f.as_slice()).collect();

    let mut values = vec![
        ("number", PrintValue::Text(&number)),
        ("status", PrintValue::Text(status)),
        ("picking_list", PrintValue::Text(&picking_label)),
        ("warehouse", PrintValue::Text(warehouse_name)),
        ("ship_to", PrintValue::Text(ship_to)),
        ("package_summary", PrintValue::Text(&package_summary)),
        ("lines", PrintValue::Rows(&rows)),
    ];
    if let Some(date) = packed_date {
        values.push(("packed_date", PrintValue::Date(date)));
    }
    if let Some(so) = packing.sales_order_number.as_deref() {
        values.push(("sales_order", PrintValue::Text(so)));
    }
    if let Some(cust) = customer_name {
        values.push(("customer", PrintValue::Text(cust)));
    }
    if let Some(reference) = packing.reference.as_deref() {
        values.push(("reference", PrintValue::Text(reference)));
    }

    compiled
        .document(packing.status.as_str(), &values, accent)
        .map_err(|_| Error::Invalid)
}

impl Download<Scope, Error> for PackingPrint {
    fn serve<'a>(&'a self, r: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let id = r
                .path
                .get("id")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let packing = self
                .warehouse
                .get_packing_list_in_tenant(r.db, r.scope, id)
                .await?
                .ok_or(Error::NotFound)?;
            let company = OrganisationId::new(packing.company_id).map_err(|_| Error::Invalid)?;
            let locations =
                resolve_locations(&self.registry, r.db, r.scope, &[packing.company_id]).await;
            let customers = resolve_customers(
                self.warehouse.parties(),
                r.db,
                r.scope,
                &[(
                    packing.customer_kind.as_deref(),
                    packing.customer_id,
                    packing.customer_code.as_deref(),
                )],
            )
            .await?;
            let warehouse_name =
                locations.display(packing.company_id, &packing.warehouse_location_code);
            let customer_name = customers.display(
                packing.customer_kind.as_deref(),
                packing.customer_id,
                packing.customer_code.as_deref(),
            );
            let zone = {
                let client = r.db.get().await?;
                bilibi_datetime::company_zone(&**client, r.scope, Some(company)).await?
            };
            let packed_date = packing.packed_at.and_then(|when| {
                jiff::Timestamp::try_from(when)
                    .ok()
                    .map(|ts| ts.to_zoned(zone).date())
            });

            let (selected, accent) = {
                let client = r.db.get().await?;
                let language = self
                    .settings
                    .get(
                        &**client,
                        r.scope,
                        Target::Company(company),
                        bilibi_templates::LANGUAGE,
                    )
                    .await?;
                let selected = self
                    .templates
                    .resolve_print(
                        &**client,
                        r.scope,
                        KEY,
                        Some(company),
                        language.value.as_str().unwrap_or("en"),
                        None,
                    )
                    .await?;
                let accent = self.branding.accent(&**client).await?;
                (selected, accent)
            };
            let compiled = CONTRACT
                .compile(&selected.language, &selected.layout)
                .map_err(|_| Error::Invalid)?;
            let inline = document(
                &compiled,
                &packing,
                warehouse_name,
                customer_name,
                packed_date,
                selected.language.split('-').next() == Some("ms"),
                accent,
            )?;
            let version = match selected.origin {
                Origin::Packaged { version } => format!("packaged-{version}"),
                Origin::Company { revision, .. } | Origin::Tenant { revision } => {
                    format!("revision-{revision}")
                }
            };
            let options = PdfOptions::default()
                .template_version(format!("{}-{version}", selected.language))
                .data_version(format!(
                    "{}-revision-{}",
                    CONTRACT.version, packing.revision
                ));
            let documents = self.artifacts.for_owner(r.scope, company, self);
            let metadata = documents
                .render_inline_document(
                    r.db,
                    Reference {
                        subject: id.to_string(),
                        kind: "packing-list".into(),
                    },
                    inline,
                    &options,
                )
                .await
                .map_err(bilibi_artifacts::Error::into_print_error)?;
            let doc = documents
                .read(r.db, &metadata.document.id)
                .await
                .map_err(bilibi_artifacts::Error::into_print_error)?;
            Ok(FileBody::inline(
                doc.bytes,
                "application/pdf",
                &format!("packing-list-{}.pdf", packing.packing_number),
            ))
        })
    }
    fn refusal_way_back(&self, _operation: &'static str) -> Option<(&'static str, &'static str)> {
        Some(("Back to packing lists", PACKING_LISTS_PATH))
    }
}
