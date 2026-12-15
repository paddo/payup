mod xero;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::{io::Write, path::PathBuf};
use xero::Xero;

#[derive(Parser)]
#[command(about = "Xero sales invoices from the command line: draft, review, approve and email")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Sign in through the browser once; stores a refresh token in ~/.config/payup/credentials.json
    Login,
    /// Search contacts by name or email; prints name, email and contact id
    Contacts { search: String },
    /// Stop Xero emailing invoices to one of a contact's extra people
    Exclude {
        /// the contact: a contact id, or a search that matches exactly one active contact
        contact: String,
        /// the email address of the contact person to leave off
        email: String,
    },
    /// Change a contact's name
    Rename {
        /// the contact: a contact id, or the exact name of one active contact
        contact: String,
        /// the new name
        name: String,
    },
    /// Create a draft sales invoice; nothing is sent
    Draft {
        /// the contact: a contact id, or a search that matches exactly one active contact
        #[arg(long)]
        to: String,
        /// a line as four values: description, quantity, unit price, Xero account code; repeat for more
        #[arg(long, num_args = 4, value_names = ["DESCRIPTION", "QUANTITY", "UNIT_PRICE", "ACCOUNT"], required = true, action = clap::ArgAction::Append, allow_hyphen_values = true)]
        line: Vec<String>,
        /// whether the unit prices include tax
        #[arg(long, value_enum)]
        prices: Prices,
        /// the Xero tax type for every line, e.g. OUTPUT; each account's default applies when this is absent
        #[arg(long)]
        tax: Option<String>,
        /// due date, YYYY-MM-DD
        #[arg(long)]
        due: String,
        #[arg(long)]
        reference: Option<String>,
        /// invoice number, e.g. ACME-012; Xero generates one when this is absent
        #[arg(long)]
        number: Option<String>,
    },
    /// Copy an invoice's contact and lines into a new draft; nothing is sent
    Clone {
        id: String,
        /// due date of the new invoice, YYYY-MM-DD
        #[arg(long)]
        due: String,
        /// replaces the copied reference
        #[arg(long)]
        reference: Option<String>,
        /// invoice number, e.g. ACME-012; Xero generates one when this is absent
        #[arg(long)]
        number: Option<String>,
    },
    /// Add lines to the end of an invoice; nothing is sent. Unit prices follow the Prices setting that `show` prints
    Add {
        id: String,
        /// a line as four values: description, quantity, unit price, Xero account code; repeat for more
        #[arg(long, num_args = 4, value_names = ["DESCRIPTION", "QUANTITY", "UNIT_PRICE", "ACCOUNT"], required = true, action = clap::ArgAction::Append, allow_hyphen_values = true)]
        line: Vec<String>,
        /// the Xero tax type for the new lines, e.g. OUTPUT; each account's default applies when this is absent
        #[arg(long)]
        tax: Option<String>,
        /// allow a change to an approved invoice that has no payment or credit; the customer sees it on the online invoice at once
        #[arg(long)]
        approved: bool,
    },
    /// Change the description of one line of an invoice
    Reword {
        id: String,
        /// the line to change, counted from 1 as `show` prints them
        #[arg(value_parser = clap::value_parser!(u32).range(1..))]
        line: u32,
        description: String,
        /// allow a change to an approved invoice that has no payment or credit; the customer sees it on the online invoice at once
        #[arg(long)]
        approved: bool,
    },
    /// Change the tax type of one line of an invoice; Xero works the tax out again
    Retax {
        id: String,
        /// the line to change, counted from 1 as `show` prints them
        #[arg(value_parser = clap::value_parser!(u32).range(1..))]
        line: u32,
        /// the Xero tax type, e.g. OUTPUT
        tax: String,
        /// allow a change to an approved invoice that has no payment or credit; the customer sees it on the online invoice at once
        #[arg(long)]
        approved: bool,
    },
    /// Attach files to an invoice; the customer sees them on the online invoice
    Attach {
        id: String,
        #[arg(required = true)]
        file: Vec<PathBuf>,
    },
    /// List sales invoices, newest change first; the last field is the invoice id
    List {
        #[arg(long, value_enum)]
        status: Option<Status>,
    },
    /// Show one invoice by id
    Show { id: String },
    /// List the spend-money lines coded to one account, oldest first
    Spent {
        /// the Xero account code that holds the costs, e.g. 429
        account: String,
        /// the first transaction date to include, YYYY-MM-DD
        #[arg(long)]
        from: String,
    },
    /// Delete a draft invoice, or void an approved invoice that has no payment
    Void {
        id: String,
        /// the invoice number, as a check that the id names the invoice you mean
        #[arg(long)]
        number: String,
    },
    /// Approve a draft invoice if needed, then email it to the contact from Xero
    Send {
        id: String,
        /// the invoice total you reviewed in `show`; send stops if Xero's total differs
        #[arg(long)]
        total: String,
        /// email an invoice that is already marked as sent, for example after a change to it
        #[arg(long)]
        again: bool,
    },
}

#[derive(Clone, ValueEnum)]
enum Prices {
    /// unit prices include tax
    Inclusive,
    /// tax is added to the unit prices
    Exclusive,
    /// no tax applies
    NoTax,
}

impl Prices {
    fn line_amount_types(&self) -> &'static str {
        match self {
            Prices::Inclusive => "Inclusive",
            Prices::Exclusive => "Exclusive",
            Prices::NoTax => "NoTax",
        }
    }
}

#[derive(Clone, ValueEnum)]
enum Status {
    Draft,
    Submitted,
    Authorised,
    Paid,
    Voided,
}

impl Status {
    fn code(&self) -> &'static str {
        match self {
            Status::Draft => "DRAFT",
            Status::Submitted => "SUBMITTED",
            Status::Authorised => "AUTHORISED",
            Status::Paid => "PAID",
            Status::Voided => "VOIDED",
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

// Names and descriptions come from Xero records that other people wrote. Control characters are
// replaced so that a value cannot break a line of output or send terminal escape codes.
fn shown(value: &Value, key: &str) -> String {
    text(value, key).chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn prompt(label: &str) -> Result<String> {
    print!("{label}: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

fn number(s: &str, what: &str) -> Result<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| anyhow!("{what} is not a number: {s}"))
}

fn iso_date(s: &str) -> Result<()> {
    let b = s.as_bytes();
    let shaped = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() });
    if !shaped {
        bail!("a date must be YYYY-MM-DD: {s}");
    }
    Ok(())
}

// Xero emails the contact's primary address and each contact person marked IncludeInEmails.
fn recipients(contact: &Value) -> Vec<String> {
    let mut all = vec![shown(contact, "EmailAddress")];
    for person in contact["ContactPersons"].as_array().into_iter().flatten() {
        if person["IncludeInEmails"].as_bool() == Some(true) {
            all.push(shown(person, "EmailAddress"));
        }
    }
    all.retain(|address| !address.is_empty());
    all
}

fn contact_line(contact: &Value) -> String {
    format!(
        "{}  <{}>  {}",
        shown(contact, "Name"),
        shown(contact, "EmailAddress"),
        shown(contact, "ContactID")
    )
}

fn search_contacts(xero: &Xero, search: &str) -> Result<Vec<Value>> {
    let found = xero.get("/Contacts", &[("searchTerm", search)])?;
    Ok(found["Contacts"].as_array().cloned().unwrap_or_default())
}

fn fetch_contact(xero: &Xero, id: &str) -> Result<Value> {
    if !is_uuid(id) {
        bail!("\"{id}\" is not a contact id");
    }
    let found = xero.get(&format!("/Contacts/{id}"), &[])?;
    found["Contacts"]
        .get(0)
        .cloned()
        .ok_or_else(|| anyhow!("no contact has the id {id}"))
}

fn resolve_contact(xero: &Xero, to: &str) -> Result<Value> {
    if is_uuid(to) {
        return fetch_contact(xero, to);
    }
    let active: Vec<Value> = search_contacts(xero, to)?
        .into_iter()
        .filter(|c| text(c, "ContactStatus") == "ACTIVE")
        .collect();
    match active.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("no active contact matches \"{to}\""),
        many => bail!(
            "\"{to}\" matches {} active contacts; pass a contact id:\n{}",
            many.len(),
            many.iter().map(contact_line).collect::<Vec<_>>().join("\n")
        ),
    }
}

fn is_named(contact: &Value, typed: &str) -> bool {
    text(contact, "Name").eq_ignore_ascii_case(typed)
}

fn fetch_invoice(xero: &Xero, id: &str) -> Result<Value> {
    if !is_uuid(id) {
        bail!("{id} is not an invoice id; take the id from `payup list`");
    }
    let found = xero.get(&format!("/Invoices/{id}"), &[("unitdp", "4")])?;
    found["Invoices"]
        .get(0)
        .cloned()
        .ok_or_else(|| anyhow!("no invoice has the id {id}"))
}

fn date<'a>(invoice: &'a Value, key: &str) -> &'a str {
    match text(invoice, &format!("{key}String")) {
        "" => text(invoice, key),
        s => s.split('T').next().unwrap_or(s),
    }
}

// The email address comes from the contact record: that is the address Xero sends to.
fn print_invoice(xero: &Xero, id: &str) -> Result<()> {
    let invoice = &fetch_invoice(xero, id)?;
    let contact = &fetch_contact(xero, text(&invoice["Contact"], "ContactID"))?;
    println!("Invoice    {}", shown(invoice, "InvoiceNumber"));
    println!("Id         {}", text(invoice, "InvoiceID"));
    println!("Type       {}", text(invoice, "Type"));
    println!("Status     {}", text(invoice, "Status"));
    println!("To         {} <{}>", shown(contact, "Name"), recipients(contact).join(", "));
    println!("Date       {}", date(invoice, "Date"));
    println!("Due        {}", date(invoice, "DueDate"));
    println!("Reference  {}", shown(invoice, "Reference"));
    println!("Prices     {}", text(invoice, "LineAmountTypes"));
    println!("Sent       {}", invoice["SentToContact"].as_bool().unwrap_or(false));
    for (i, line) in invoice["LineItems"].as_array().into_iter().flatten().enumerate() {
        println!(
            "  {}. {} x {} = {}  [{} {}]  {}",
            i + 1,
            line["Quantity"],
            line["UnitAmount"],
            line["LineAmount"],
            shown(line, "AccountCode"),
            shown(line, "TaxType"),
            shown(line, "Description")
        );
    }
    for attachment in invoice["Attachments"].as_array().into_iter().flatten() {
        println!("Attached   {}", shown(attachment, "FileName"));
    }
    println!("Subtotal   {}", invoice["SubTotal"]);
    println!("Tax        {}", invoice["TotalTax"]);
    println!("Total      {} {}", invoice["Total"], text(invoice, "CurrencyCode"));
    Ok(())
}

// The status that removes an invoice: Xero deletes a draft and voids an approved invoice.
fn removal_status(status: &str) -> Option<&'static str> {
    match status {
        "DRAFT" | "SUBMITTED" => Some("DELETED"),
        "AUTHORISED" => Some("VOIDED"),
        _ => None,
    }
}

fn has_payment(invoice: &Value) -> bool {
    ["AmountPaid", "AmountCredited"].into_iter().any(|key| invoice[key].as_f64().unwrap_or(0.0) != 0.0)
}

fn check_editable(invoice: &Value, approved: bool) -> Result<()> {
    let (kind, status, number) = (text(invoice, "Type"), text(invoice, "Status"), shown(invoice, "InvoiceNumber"));
    if kind != "ACCREC" {
        bail!("{number} is not a sales invoice (type {kind})");
    }
    match status {
        "DRAFT" => Ok(()),
        "AUTHORISED" if has_payment(invoice) => bail!("{number} has a payment or a credit against it; nothing was changed"),
        "AUTHORISED" if approved => Ok(()),
        "AUTHORISED" => bail!("{number} is approved; nothing was changed. Pass --approved to change it"),
        _ => bail!("{number} has the status {status}; only a draft or an approved invoice can be changed"),
    }
}

fn same_amount(actual: Option<f64>, expected: f64) -> bool {
    actual.is_some_and(|a| (a - expected).abs() < 0.005)
}

// The fields of a line that payup writes back to Xero. A line can hold a discount rate or a
// discount amount, and Xero returns both, so only the rate is sent when there is one.
fn copy_line(source: &Value) -> Value {
    let mut copy = json!({});
    for key in ["Description", "Quantity", "UnitAmount", "ItemCode", "AccountCode", "TaxType", "TaxAmount", "Tracking"] {
        if !source[key].is_null() {
            copy[key] = source[key].clone();
        }
    }
    let discount = if source["DiscountRate"].is_null() { "DiscountAmount" } else { "DiscountRate" };
    if !source[discount].is_null() {
        copy[discount] = source[discount].clone();
    }
    copy
}

// The stored tax amount belongs to the old tax type, so it is left out and Xero works it out again.
fn retaxed_line(source: &Value, tax: &str) -> Value {
    let mut copy = copy_line(source);
    copy["TaxType"] = json!(tax);
    copy.as_object_mut().expect("a line is an object").remove("TaxAmount");
    copy
}

// `tax` is the new tax type on the line that retax changed, and None on every other line.
fn retaxed_as_asked(was: &Value, is: &Value, tax: Option<&str>) -> bool {
    let same = |key: &str| was[key] == is[key];
    let taxed = match tax {
        Some(tax) => text(is, "TaxType") == tax,
        None => same("TaxType") && same("TaxAmount"),
    };
    taxed && ["Description", "Quantity", "UnitAmount", "LineAmount", "AccountCode", "ItemCode", "DiscountRate", "Tracking"].into_iter().all(same)
}

// Xero can return a whole number as 18 or 18.0, which are different JSON values, so numbers are compared as f64.
fn added_as_asked(asked: &Value, is: &Value) -> bool {
    text(is, "Description").trim() == text(asked, "Description").trim()
        && text(is, "AccountCode") == text(asked, "AccountCode")
        && (asked["TaxType"].is_null() || is["TaxType"] == asked["TaxType"])
        && ["Quantity", "UnitAmount"].into_iter().all(|key| is[key].as_f64() == asked[key].as_f64())
}

// Xero's line amount holds the tax only when the transaction's amounts are tax inclusive.
fn before_tax(line_amount_types: &str, line: &Value) -> f64 {
    let amount = line["LineAmount"].as_f64().unwrap_or(0.0);
    match line_amount_types {
        "Inclusive" => amount - line["TaxAmount"].as_f64().unwrap_or(0.0),
        _ => amount,
    }
}

fn draft_lines(values: &[String], tax: Option<&str>) -> Result<Vec<Value>> {
    values
        .chunks(4)
        .map(|l| {
            if l[3].is_empty() || l[3].starts_with('-') {
                bail!("--line takes four values: description, quantity, unit price, account code; \"{}\" is not an account code", l[3]);
            }
            let mut line = json!({
                "Description": l[0],
                "Quantity": number(&l[1], "quantity")?,
                "UnitAmount": number(&l[2], "unit price")?,
                "AccountCode": l[3],
            });
            if let Some(tax) = tax {
                line["TaxType"] = json!(tax);
            }
            Ok(line)
        })
        .collect()
}

fn update_lines(xero: &Xero, before: &Value, lines: Vec<Value>) -> Result<Value> {
    let id = text(before, "InvoiceID");
    let update = json!({ "Invoices": [{ "InvoiceID": id, "LineAmountTypes": before["LineAmountTypes"], "LineItems": lines }] });
    xero.post(&format!("/Invoices/{id}?unitdp=4"), &update)?;
    let after = fetch_invoice(xero, id)
        .context("Xero accepted the update, but payup could not read the invoice back; run `payup show` before you retry")?;
    for key in ["Status", "LineAmountTypes", "CurrencyRate"] {
        if after[key] != before[key] {
            bail!("the update also changed {key} from {} to {}; check the invoice in Xero before you retry", before[key], after[key]);
        }
    }
    Ok(after)
}

fn create_draft(xero: &Xero, invoice: Value) -> Result<()> {
    let created = xero.put("/Invoices?unitdp=4", &json!({ "Invoices": [invoice] }))?;
    let made = &created["Invoices"][0];
    let id = text(made, "InvoiceID");
    if !is_uuid(id) || id.chars().all(|c| c == '0' || c == '-') || made["HasErrors"].as_bool() == Some(true) {
        bail!("Xero did not create the invoice; run `payup list --status draft` before you retry\n{created}");
    }
    println!("Created    {id}");
    print_invoice(xero, id)
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Login => {
            let client_id = match xero::stored_client_id() {
                Some(stored) => {
                    let typed = prompt(&format!("Client id (press Enter to keep {stored})"))?;
                    if typed.is_empty() { stored } else { typed }
                }
                None => {
                    println!(
                        "payup signs in through your own Xero app. Open the app at {}, go to Configuration and copy the Client id.\nIf you have no app yet, create one first: the README lists the steps.",
                        xero::APPS_URL
                    );
                    xero::open_in_browser(xero::APPS_URL);
                    prompt("Client id")?
                }
            };
            let organisation = xero::login(&client_id)?;
            println!("Signed in to {organisation}");
        }
        Cmd::Contacts { search } => {
            for contact in search_contacts(&Xero::connect()?, &search)? {
                println!("{}  {}", shown(&contact, "ContactStatus"), contact_line(&contact));
            }
        }
        Cmd::Exclude { contact, email } => {
            let xero = Xero::connect()?;
            let id = text(&resolve_contact(&xero, &contact)?, "ContactID").to_string();
            // A search result can leave out contact persons; the full record comes from the id.
            let before = fetch_contact(&xero, &id)?;
            if text(&before, "EmailAddress").eq_ignore_ascii_case(&email) {
                bail!("{email} is the contact's primary address; Xero always emails it");
            }
            let people = before["ContactPersons"].as_array().cloned().unwrap_or_default();
            if !people.iter().any(|p| text(p, "EmailAddress").eq_ignore_ascii_case(&email)) {
                bail!("{} has no contact person with the address {email}", text(&before, "Name"));
            }
            // Xero replaces the whole list of contact persons, so every person is sent back.
            let updated: Vec<Value> = people
                .iter()
                .map(|person| {
                    let mut copy = json!({});
                    for key in ["FirstName", "LastName", "EmailAddress", "IncludeInEmails"] {
                        if !person[key].is_null() {
                            copy[key] = person[key].clone();
                        }
                    }
                    if text(person, "EmailAddress").eq_ignore_ascii_case(&email) {
                        copy["IncludeInEmails"] = json!(false);
                    }
                    copy
                })
                .collect();
            xero.post(&format!("/Contacts/{id}"), &json!({ "Contacts": [{ "ContactID": id, "ContactPersons": updated }] }))?;
            let after = fetch_contact(&xero, &id)?;
            let kept = after["ContactPersons"].as_array().map(Vec::len).unwrap_or(0);
            if kept != people.len() {
                bail!("{} had {} contact persons and now has {kept}; check the contact in Xero", text(&after, "Name"), people.len());
            }
            println!("{} now emails: {}", text(&after, "Name"), recipients(&after).join(", "));
        }
        Cmd::Rename { contact, name } => {
            let xero = Xero::connect()?;
            let before = resolve_contact(&xero, &contact)?;
            // The search also matches on email addresses and people's names, so a name must match in full.
            if !is_uuid(&contact) && !is_named(&before, &contact) {
                bail!(
                    "\"{contact}\" is not the exact name of the contact it matches; nothing was changed. Pass the exact name or the contact id:\n{}",
                    contact_line(&before)
                );
            }
            let id = text(&before, "ContactID").to_string();
            println!("Renaming {}  {id}", shown(&before, "Name"));
            // Xero trims the name it stores.
            let name = name.trim();
            xero.post(&format!("/Contacts/{id}"), &json!({ "Contacts": [{ "ContactID": id, "Name": name }] }))?;
            let after = fetch_contact(&xero, &id)?;
            if text(&after, "Name") != name {
                bail!("the contact is still named {}; check the contact in Xero", text(&after, "Name"));
            }
            println!("{} is now {}  {id}", text(&before, "Name"), text(&after, "Name"));
        }
        Cmd::Draft { to, line, prices, tax, due, reference, number: invoice_number } => {
            iso_date(&due)?;
            let lines = draft_lines(&line, tax.as_deref())?;
            let xero = Xero::connect()?;
            let contact = resolve_contact(&xero, &to)?;
            let mut invoice = json!({
                "Type": "ACCREC",
                "Status": "DRAFT",
                "Contact": { "ContactID": text(&contact, "ContactID") },
                "LineAmountTypes": prices.line_amount_types(),
                "DueDate": due,
                "LineItems": lines,
            });
            if let Some(reference) = reference {
                invoice["Reference"] = json!(reference);
            }
            if let Some(invoice_number) = invoice_number {
                invoice["InvoiceNumber"] = json!(invoice_number);
            }
            create_draft(&xero, invoice)?;
        }
        Cmd::Clone { id, due, reference, number: invoice_number } => {
            iso_date(&due)?;
            let xero = Xero::connect()?;
            let source = fetch_invoice(&xero, &id)?;
            if text(&source, "Type") != "ACCREC" {
                bail!("{id} is not a sales invoice (type {})", text(&source, "Type"));
            }
            let lines: Vec<Value> = source["LineItems"]
                .as_array()
                .into_iter()
                .flatten()
                .map(copy_line)
                .collect();
            let mut invoice = json!({
                "Type": "ACCREC",
                "Status": "DRAFT",
                "Contact": { "ContactID": text(&source["Contact"], "ContactID") },
                "DueDate": due,
                "LineItems": lines,
            });
            for key in ["LineAmountTypes", "CurrencyCode", "BrandingThemeID"] {
                if !source[key].is_null() {
                    invoice[key] = source[key].clone();
                }
            }
            match reference {
                Some(reference) => invoice["Reference"] = json!(reference),
                None if !source["Reference"].is_null() => invoice["Reference"] = source["Reference"].clone(),
                None => {}
            }
            if let Some(invoice_number) = invoice_number {
                invoice["InvoiceNumber"] = json!(invoice_number);
            }
            create_draft(&xero, invoice)?;
        }
        Cmd::Add { id, line, tax, approved } => {
            let added = draft_lines(&line, tax.as_deref())?;
            let xero = Xero::connect()?;
            let before = fetch_invoice(&xero, &id)?;
            check_editable(&before, approved)?;
            let lines = before["LineItems"].as_array().cloned().unwrap_or_default();
            // Xero deletes any line left out of an update, so every line is sent back by its id.
            let updated: Vec<Value> = lines
                .iter()
                .map(|source| {
                    let mut copy = copy_line(source);
                    copy["LineItemID"] = source["LineItemID"].clone();
                    copy
                })
                .chain(added.iter().cloned())
                .collect();
            let after = update_lines(&xero, &before, updated)?;
            let now = after["LineItems"].as_array().cloned().unwrap_or_default();
            let as_asked = now.len() == lines.len() + added.len()
                && lines.iter().zip(&now).all(|(was, is)| retaxed_as_asked(was, is, None))
                && added.iter().zip(&now[lines.len()..]).all(|(asked, is)| added_as_asked(asked, is));
            if !as_asked {
                bail!("the lines are not as expected after the update; check the invoice in Xero before you retry");
            }
            print_invoice(&xero, &id)?;
        }
        Cmd::Reword { id, line, description, approved } => {
            let xero = Xero::connect()?;
            let before = fetch_invoice(&xero, &id)?;
            check_editable(&before, approved)?;
            let lines = before["LineItems"].as_array().cloned().unwrap_or_default();
            let index = line as usize - 1;
            if index >= lines.len() {
                bail!("{} has {} lines", text(&before, "InvoiceNumber"), lines.len());
            }
            // Xero deletes any line left out of an update, so every line is sent back by its id.
            let updated: Vec<Value> = lines
                .iter()
                .enumerate()
                .map(|(i, source)| {
                    let mut copy = copy_line(source);
                    copy["LineItemID"] = source["LineItemID"].clone();
                    if i == index {
                        copy["Description"] = json!(description);
                    }
                    copy
                })
                .collect();
            let after = update_lines(&xero, &before, updated)?;
            let now = after["LineItems"].as_array().cloned().unwrap_or_default();
            let unchanged = now.len() == lines.len()
                && after["Total"] == before["Total"]
                && lines.iter().zip(&now).enumerate().all(|(i, (was, is))| {
                    let same = |key: &str| was[key] == is[key];
                    let described = if i == index { text(is, "Description") == description } else { same("Description") };
                    described
                        && ["Quantity", "UnitAmount", "LineAmount", "TaxAmount", "AccountCode", "TaxType", "ItemCode", "DiscountRate", "Tracking"]
                            .into_iter()
                            .all(same)
                });
            if !unchanged {
                bail!("the update changed more than the description of line {line}; check the invoice in Xero");
            }
            print_invoice(&xero, &id)?;
        }
        Cmd::Retax { id, line, tax, approved } => {
            let xero = Xero::connect()?;
            let before = fetch_invoice(&xero, &id)?;
            check_editable(&before, approved)?;
            let lines = before["LineItems"].as_array().cloned().unwrap_or_default();
            let index = line as usize - 1;
            if index >= lines.len() {
                bail!("{} has {} lines", text(&before, "InvoiceNumber"), lines.len());
            }
            // Xero deletes any line left out of an update, so every line is sent back by its id.
            let updated: Vec<Value> = lines
                .iter()
                .enumerate()
                .map(|(i, source)| {
                    let mut copy = if i == index { retaxed_line(source, &tax) } else { copy_line(source) };
                    copy["LineItemID"] = source["LineItemID"].clone();
                    copy
                })
                .collect();
            let after = update_lines(&xero, &before, updated)?;
            let now = after["LineItems"].as_array().cloned().unwrap_or_default();
            let as_asked = now.len() == lines.len()
                && lines.iter().zip(&now).enumerate().all(|(i, (was, is))| retaxed_as_asked(was, is, (i == index).then_some(tax.as_str())));
            if !as_asked {
                bail!("the update changed more than the tax type of line {line}; check the invoice in Xero");
            }
            print_invoice(&xero, &id)?;
        }
        Cmd::Attach { id, file } => {
            let files = file
                .iter()
                .map(|path| {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or_else(|| anyhow!("{} has no usable file name", path.display()))?;
                    let real = path.canonicalize().with_context(|| format!("reading {}", path.display()))?;
                    if real.components().any(|c| c.as_os_str() == "payup") && real.to_string_lossy().contains("/.config/payup/") {
                        bail!("{} is payup's own credentials; it cannot be attached", path.display());
                    }
                    let bytes = std::fs::read(&real).with_context(|| format!("reading {}", path.display()))?;
                    Ok((name.to_string(), bytes))
                })
                .collect::<Result<Vec<_>>>()?;
            let xero = Xero::connect()?;
            let invoice = fetch_invoice(&xero, &id)?;
            // The customer can open an attachment on the online invoice at once, so only a draft takes one.
            if text(&invoice, "Type") != "ACCREC" || text(&invoice, "Status") != "DRAFT" {
                bail!("{id} is not a draft sales invoice ({} {})", text(&invoice, "Type"), text(&invoice, "Status"));
            }
            for (name, bytes) in files {
                xero.attach(&id, &name, bytes)?;
                println!("Attached {name}");
            }
        }
        Cmd::List { status } => {
            let mut query = vec![("where", "Type==\"ACCREC\""), ("order", "UpdatedDateUTC DESC"), ("page", "1")];
            if let Some(status) = &status {
                query.push(("Statuses", status.code()));
            }
            let found = Xero::connect()?.get("/Invoices", &query)?;
            let invoices = found["Invoices"].as_array().cloned().unwrap_or_default();
            if invoices.len() >= 100 {
                eprintln!("Showing the first page only; narrow it with --status");
            }
            for invoice in &invoices {
                println!(
                    "{}  {}  {}  {}  {} {}  {}",
                    shown(invoice, "InvoiceNumber"),
                    text(invoice, "Status"),
                    date(invoice, "Date"),
                    shown(&invoice["Contact"], "Name"),
                    invoice["Total"],
                    text(invoice, "CurrencyCode"),
                    text(invoice, "InvoiceID")
                );
            }
        }
        Cmd::Show { id } => print_invoice(&Xero::connect()?, &id)?,
        Cmd::Spent { account, from } => {
            iso_date(&from)?;
            let filter = format!(
                "Type==\"SPEND\" AND Status==\"AUTHORISED\" AND Date>=DateTime({}, {}, {})",
                &from[..4],
                &from[5..7],
                &from[8..]
            );
            let xero = Xero::connect()?;
            for page in 1.. {
                let page = page.to_string();
                let found = xero.get("/BankTransactions", &[("where", filter.as_str()), ("order", "Date"), ("page", page.as_str())])?;
                let transactions = found["BankTransactions"].as_array().cloned().unwrap_or_default();
                for transaction in &transactions {
                    let lines = transaction["LineItems"].as_array().into_iter().flatten();
                    for line in lines.filter(|line| text(line, "AccountCode") == account) {
                        println!(
                            "{}  {}  {:.2} + {} tax ({} {})  {}  {}",
                            date(transaction, "Date"),
                            shown(&transaction["Contact"], "Name"),
                            before_tax(text(transaction, "LineAmountTypes"), line),
                            line["TaxAmount"],
                            line["LineAmount"],
                            text(transaction, "LineAmountTypes"),
                            text(transaction, "CurrencyCode"),
                            shown(line, "Description")
                        );
                    }
                }
                if transactions.len() < 100 {
                    break;
                }
            }
        }
        Cmd::Void { id, number: expected } => {
            let xero = Xero::connect()?;
            let invoice = fetch_invoice(&xero, &id)?;
            let number = text(&invoice, "InvoiceNumber");
            if text(&invoice, "Type") != "ACCREC" {
                bail!("{id} is not a sales invoice (type {})", text(&invoice, "Type"));
            }
            if number != expected {
                bail!("{id} is invoice {number}, not {expected}; nothing was changed");
            }
            let status = text(&invoice, "Status");
            let target = removal_status(status)
                .ok_or_else(|| anyhow!("{number} has the status {status}; only a draft or an approved invoice can be removed"))?;
            if has_payment(&invoice) {
                bail!("{number} has a payment or a credit against it; remove that in Xero first");
            }
            let update = json!({ "Invoices": [{ "InvoiceID": id, "Status": target }] });
            let updated = xero.post(&format!("/Invoices/{id}"), &update)?;
            let now = text(&updated["Invoices"][0], "Status");
            if now != target {
                bail!("Xero left {number} with the status {now}\n{updated}");
            }
            println!("{number} is now {now}");
        }
        Cmd::Send { id, total, again } => {
            let expected = number(&total, "total")?;
            let xero = Xero::connect()?;
            let invoice = fetch_invoice(&xero, &id)?;
            if !same_amount(invoice["Total"].as_f64(), expected) {
                bail!("the invoice total is {}, not {total}; nothing was approved or sent. Run `payup show` again", invoice["Total"]);
            }
            // Bills share the Invoices endpoint, and approving one posts it to the ledger.
            if text(&invoice, "Type") != "ACCREC" {
                bail!("{id} is not a sales invoice (type {})", text(&invoice, "Type"));
            }
            let contact = fetch_contact(&xero, text(&invoice["Contact"], "ContactID"))?;
            let number = text(&invoice, "InvoiceNumber");
            if text(&contact, "EmailAddress").is_empty() {
                bail!("{} has no email address in Xero; nothing was approved or sent", text(&contact, "Name"));
            }
            if invoice["SentToContact"].as_bool() == Some(true) && !again {
                bail!("{number} is already marked as sent; nothing was sent. Pass --again to email it again");
            }
            let status = text(&invoice, "Status");
            if status != "DRAFT" && status != "AUTHORISED" {
                bail!("{id} has the status {status}; only a DRAFT or AUTHORISED invoice can be sent");
            }
            let to = recipients(&contact).join(", ");
            println!("Sending {number}, total {} {}, to {} <{to}>", invoice["Total"], text(&invoice, "CurrencyCode"), shown(&contact, "Name"));
            if status == "DRAFT" {
                let update = json!({ "Invoices": [{ "InvoiceID": id, "Status": "AUTHORISED" }] });
                let updated = xero.post(&format!("/Invoices/{id}?unitdp=4"), &update)?;
                if text(&updated["Invoices"][0], "Status") != "AUTHORISED" {
                    bail!("Xero did not approve {number}; nothing was sent\n{updated}");
                }
                println!("Approved {number}");
            }
            xero.post(&format!("/Invoices/{id}/Email"), &json!({})).with_context(|| {
                format!("{number} is approved but the email was not confirmed. Xero may still have sent it; check the invoice's history in Xero before you send again")
            })?;
            println!("Xero accepted the email of {number} to {} <{to}>", shown(&contact, "Name"));
            if invoice["SentToContact"].as_bool() == Some(true) {
                return Ok(());
            }
            let mark = json!({ "Invoices": [{ "InvoiceID": id, "SentToContact": true }] });
            xero.post(&format!("/Invoices/{id}"), &mark)
                .with_context(|| format!("{number} was emailed, but Xero did not mark it as sent; do not send it again"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retaxed_line_drops_its_old_tax_amount() {
        let line = retaxed_line(&json!({ "Description": "Travel", "UnitAmount": 50.0, "TaxType": "NONE", "TaxAmount": 0.0 }), "OUTPUT");
        assert_eq!(line, json!({ "Description": "Travel", "UnitAmount": 50.0, "TaxType": "OUTPUT" }));
    }

    #[test]
    fn a_retax_changes_only_the_tax_of_its_line() {
        let was = json!({ "Description": "Travel", "LineAmount": 45.0, "TaxType": "NONE", "TaxAmount": 0.0 });
        let taxed = json!({ "Description": "Travel", "LineAmount": 45.0, "TaxType": "OUTPUT", "TaxAmount": 4.5 });
        assert!(retaxed_as_asked(&was, &taxed, Some("OUTPUT")));
        assert!(retaxed_as_asked(&was, &was, None));
        assert!(!retaxed_as_asked(&was, &taxed, None));
        let repriced = json!({ "Description": "Travel", "LineAmount": 44.99, "TaxType": "OUTPUT", "TaxAmount": 4.5 });
        assert!(!retaxed_as_asked(&was, &repriced, Some("OUTPUT")));
    }

    #[test]
    fn an_added_line_must_match_what_was_asked() {
        let asked = json!({ "Description": "Parking", "Quantity": 1.0, "UnitAmount": 18.0, "AccountCode": "429", "TaxType": "OUTPUT" });
        let stored = |price: Value, tax: &str| json!({ "Description": "Parking", "Quantity": 1, "UnitAmount": price, "AccountCode": "429", "TaxType": tax });
        assert!(added_as_asked(&asked, &stored(json!(18), "OUTPUT")));
        assert!(!added_as_asked(&asked, &stored(json!(18.01), "OUTPUT")));
        assert!(!added_as_asked(&asked, &stored(json!(18), "INPUT")));
    }

    #[test]
    fn uuid_shape() {
        assert!(is_uuid("123e4567-e89b-42d3-a456-426614174000"));
        assert!(!is_uuid("ACME-012"));
        assert!(!is_uuid(""));
    }

    #[test]
    fn iso_date_shape() {
        assert!(iso_date("2027-01-31").is_ok());
        assert!(iso_date("31/01/2027").is_err());
        assert!(iso_date("2027-1-31").is_err());
    }

    #[test]
    fn the_amount_before_tax_follows_the_line_amount_type() {
        let line = json!({ "LineAmount": 110.0, "TaxAmount": 10.0 });
        assert_eq!(before_tax("Inclusive", &line), 100.0);
        assert_eq!(before_tax("Exclusive", &line), 110.0);
        assert_eq!(before_tax("NoTax", &line), 110.0);
    }

    #[test]
    fn numbers_reject_text_and_infinity() {
        assert_eq!(number("-50", "unit price").unwrap(), -50.0);
        assert!(number("two", "quantity").is_err());
        assert!(number("inf", "quantity").is_err());
    }

    #[test]
    fn each_draft_line_has_its_own_account() {
        let cli = Cli::try_parse_from([
            "payup", "draft", "--to", "Acme", "--prices", "exclusive", "--due", "2027-01-31",
            "--line", "Fee", "1", "1500", "200", "--line", "Credit", "1", "-50.25", "260",
        ])
        .unwrap();
        let Cmd::Draft { line, .. } = cli.cmd else { panic!("not a draft") };
        assert_eq!(
            json!(draft_lines(&line, None).unwrap()),
            json!([
                { "Description": "Fee", "Quantity": 1.0, "UnitAmount": 1500.0, "AccountCode": "200" },
                { "Description": "Credit", "Quantity": 1.0, "UnitAmount": -50.25, "AccountCode": "260" },
            ])
        );
        assert!(draft_lines(&line, Some("OUTPUT")).unwrap().iter().all(|l| l["TaxType"] == "OUTPUT"));
    }

    #[test]
    fn a_draft_line_rejects_a_flag_or_nothing_as_its_account() {
        let parse = |last: &str| {
            let cli = Cli::try_parse_from([
                "payup", "draft", "--to", "Acme", "--prices", "exclusive", "--due", "2027-01-31",
                "--line", "Fee", "1", "1500", last,
            ])
            .unwrap();
            let Cmd::Draft { line, .. } = cli.cmd else { panic!("not a draft") };
            draft_lines(&line, None)
        };
        assert!(parse("--tax=OUTPUT").is_err());
        assert!(parse("").is_err());
        assert!(parse("200").is_ok());
    }

    #[test]
    fn rename_takes_a_search_only_when_it_is_the_whole_name() {
        let contact = json!({ "Name": "Acme Pty Ltd", "EmailAddress": "smith@acme.example" });
        assert!(is_named(&contact, "Acme Pty Ltd"));
        assert!(is_named(&contact, "acme pty ltd"));
        assert!(!is_named(&contact, "Acme"));
        assert!(!is_named(&contact, "smith"));
    }

    #[test]
    fn a_line_copy_keeps_one_discount_field() {
        let rate = copy_line(&json!({ "Description": "a", "DiscountRate": 10.0, "DiscountAmount": 5.0, "LineAmount": 45.0 }));
        assert_eq!(rate, json!({ "Description": "a", "DiscountRate": 10.0 }));
        let amount = copy_line(&json!({ "Description": "a", "DiscountAmount": 5.0 }));
        assert_eq!(amount, json!({ "Description": "a", "DiscountAmount": 5.0 }));
    }

    #[test]
    fn only_unpaid_open_invoices_can_be_removed() {
        assert_eq!(removal_status("DRAFT"), Some("DELETED"));
        assert_eq!(removal_status("AUTHORISED"), Some("VOIDED"));
        assert_eq!(removal_status("PAID"), None);
        assert_eq!(removal_status("VOIDED"), None);
    }

    #[test]
    fn an_approved_invoice_changes_only_on_request_and_without_payment() {
        let invoice = |status: &str, paid: f64| json!({ "Type": "ACCREC", "Status": status, "AmountPaid": paid });
        assert!(check_editable(&invoice("DRAFT", 0.0), false).is_ok());
        assert!(check_editable(&invoice("AUTHORISED", 0.0), false).is_err());
        assert!(check_editable(&invoice("AUTHORISED", 0.0), true).is_ok());
        assert!(check_editable(&invoice("AUTHORISED", 10.0), true).is_err());
        let credited = json!({ "Type": "ACCREC", "Status": "AUTHORISED", "AmountPaid": 0.0, "AmountCredited": 10.0 });
        assert!(check_editable(&credited, true).is_err());
        assert!(check_editable(&invoice("PAID", 10.0), true).is_err());
        assert!(check_editable(&invoice("VOIDED", 0.0), true).is_err());
        assert!(check_editable(&json!({ "Type": "ACCPAY", "Status": "DRAFT" }), true).is_err());
    }

    #[test]
    fn send_total_must_match() {
        assert!(same_amount(Some(1815.0), 1815.0));
        assert!(!same_amount(Some(1815.0), 1851.0));
        assert!(!same_amount(None, 0.0));
    }

    #[test]
    fn recipients_are_the_primary_address_and_included_people() {
        let contact = json!({
            "EmailAddress": "accounts@acme.example",
            "ContactPersons": [
                { "EmailAddress": "included@acme.example", "IncludeInEmails": true },
                { "EmailAddress": "excluded@acme.example", "IncludeInEmails": false },
                { "EmailAddress": "", "IncludeInEmails": true },
            ],
        });
        assert_eq!(recipients(&contact), ["accounts@acme.example", "included@acme.example"]);
    }
}
