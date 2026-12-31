//! Picking list PDF download backed by Base Templates and Base Artifacts.
use crate::contributions::VIEW;
use crate::display_names::{resolve_customers, resolve_locations};
use crate::picking_contributions::PICKING_LISTS_PATH;
use crate::picking_layout::{CONTRACT, KEY};
use crate::{PickingList, PickingListLine, PickingStatus, Warehouse};
use bilibi_agent_api::Registry;
use bilibi_artifacts::{Artifacts, Operation, Owner, PdfOptions, Reference};
use bilibi_branding::Branding;
use bilibi_database::{Error, Result};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{Settings, Target};
use bilibi_templates::{CompiledPrint, Origin, PrintFacts, PrintValue, Templates};
use bilibi_tenancy::{ProofFuture, Scope};
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use rust_decimal::Decimal;
use std::sync::Arc;

pub(crate) const SERVICE: &str = "supply_chain/warehouse.picking-print";

pub(crate) struct PickingPrint {
    warehouse: Arc<Warehouse>,
    artifacts: Arc<Artifacts>,
    templates: Arc<Templates>,
    branding: Arc<Branding>,
    settings: Arc<Settings>,
    registry: Arc<Registry>,
}

impl PickingPrint {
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
        .filter(|r| r.kind == "picking-list")
        .and_then(|r| r.subject.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

impl Owner for PickingPrint {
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
                "SELECT id FROM supply_chain_warehouse_picking_lists \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&s.tenant(), &company.get(), &id],
            )
            .await?
            .ok_or(Error::NotFound)?;
            Ok(())
        })
    }
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|s| !s.trim().is_empty())
}

fn document(
    compiled: &CompiledPrint<'_>,
    list: &PickingList,
    warehouse_name: &str,
    customer_name: Option<&str>,
    malay: bool,
    accent: bilibi_ui::Accent,
) -> Result<bilibi_artifacts::InlineDocument> {
    let status = match (malay, list.status) {
        (false, PickingStatus::Draft) => "Draft",
        (false, PickingStatus::InProgress) => "In progress",
        (false, PickingStatus::Picked) => "Picked",
        (false, PickingStatus::Packed) => "Packed",
        (false, PickingStatus::Cancelled) => "Cancelled",
        (true, PickingStatus::Draft) => "Draf",
        (true, PickingStatus::InProgress) => "Dalam proses",
        (true, PickingStatus::Picked) => "Dikutip",
        (true, PickingStatus::Packed) => "Dibungkus",
        (true, PickingStatus::Cancelled) => "Dibatalkan",
    };
    let number = format!("PKL-{}", list.picking_number);
    let line_count = list.lines.len();
    let line_summary = if malay {
        format!("{line_count} baris")
    } else if line_count == 1 {
        "1 line".into()
    } else {
        format!("{line_count} lines")
    };

    // Keep owned strings alive for borrowed PrintValue::Text slices.
    struct RowOwned {
        seq: i64,
        bin: Option<String>,
        item: String,
        unit: String,
        requested: Decimal,
        picked: Decimal,
        remaining: Decimal,
        short_reason: Option<String>,
    }

    let mut sorted_lines: Vec<&PickingListLine> = list.lines.iter().collect();
    sorted_lines.sort_by_key(|l| (l.pick_sequence, l.line_number));

    let mut owned_rows = Vec::with_capacity(sorted_lines.len());
    for line in sorted_lines {
        let item = match non_blank(line.description.as_deref()) {
            Some(desc) => format!("{} - {desc}", line.item_ref),
            None => line.item_ref.clone(),
        };
        owned_rows.push(RowOwned {
            seq: i64::from(line.pick_sequence),
            bin: non_blank(line.bin_code.as_deref()).map(str::to_owned),
            item,
            unit: line.unit.clone(),
            requested: line.requested_quantity.normalize(),
            picked: line.picked_quantity.normalize(),
            remaining: line.remaining_quantity().normalize(),
            short_reason: non_blank(line.short_reason.as_deref()).map(str::to_owned),
        });
    }

    let mut built_rows: Vec<Vec<(&'static str, PrintValue<'_>)>> =
        Vec::with_capacity(owned_rows.len());
    for row in &owned_rows {
        let mut fields = vec![
            ("seq", PrintValue::Integer(row.seq)),
            ("item", PrintValue::Text(&row.item)),
            ("unit", PrintValue::Text(&row.unit)),
            ("requested", PrintValue::Decimal(row.requested)),
            ("picked", PrintValue::Decimal(row.picked)),
            ("remaining", PrintValue::Decimal(row.remaining)),
        ];
        if let Some(bin) = row.bin.as_deref() {
            fields.push(("bin", PrintValue::Text(bin)));
        }
        if let Some(reason) = row.short_reason.as_deref() {
            fields.push(("short_reason", PrintValue::Text(reason)));
        }
        built_rows.push(fields);
    }
    let rows: Vec<PrintFacts<'_>> = built_rows.iter().map(|f| f.as_slice()).collect();

    let mut values = vec![
        ("number", PrintValue::Text(&number)),
        ("status", PrintValue::Text(status)),
        ("warehouse", PrintValue::Text(warehouse_name)),
        ("line_summary", PrintValue::Text(&line_summary)),
        ("lines", PrintValue::Rows(&rows)),
    ];
    if let Some(so) = non_blank(list.sales_order_number.as_deref()) {
        values.push(("sales_order", PrintValue::Text(so)));
    }
    if let Some(cust) = non_blank(customer_name) {
        values.push(("customer", PrintValue::Text(cust)));
    }
    if let Some(reference) = non_blank(list.reference.as_deref()) {
        values.push(("reference", PrintValue::Text(reference)));
    }
    if let Some(notes) = non_blank(list.notes.as_deref()) {
        values.push(("notes", PrintValue::Text(notes)));
    }

    compiled
        .document(list.status.as_str(), &values, accent)
        .map_err(|_| Error::Invalid)
}

impl Download<Scope, Error> for PickingPrint {
    fn serve<'a>(&'a self, r: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let id = r
                .path
                .get("id")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let list = self
                .warehouse
                .get_picking_list_in_tenant(r.db, r.scope, id)
                .await?
                .ok_or(Error::NotFound)?;
            let company = OrganisationId::new(list.company_id).map_err(|_| Error::Invalid)?;
            let locations =
                resolve_locations(&self.registry, r.db, r.scope, &[list.company_id]).await;
            let customers = resolve_customers(
                self.warehouse.parties(),
                r.db,
                r.scope,
                &[(
                    list.customer_kind.as_deref(),
                    list.customer_id,
                    list.customer_code.as_deref(),
                )],
            )
            .await?;
            let warehouse_name = locations.display(list.company_id, &list.warehouse_location_code);
            let customer_name = customers.display(
                list.customer_kind.as_deref(),
                list.customer_id,
                list.customer_code.as_deref(),
            );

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
                &list,
                warehouse_name,
                customer_name,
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
                .data_version(format!("{}-revision-{}", CONTRACT.version, list.revision));
            let documents = self.artifacts.for_owner(r.scope, company, self);
            let metadata = documents
                .render_inline_document(
                    r.db,
                    Reference {
                        subject: id.to_string(),
                        kind: "picking-list".into(),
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
                &format!("picking-list-{}.pdf", list.picking_number),
            ))
        })
    }
    fn refusal_way_back(&self, _operation: &'static str) -> Option<(&'static str, &'static str)> {
        Some(("Back to picking lists", PICKING_LISTS_PATH))
    }
}
