# payup

Xero sales invoices from the command line: draft, review, approve and email. payup talks to one Xero organisation through the Xero Accounting API, and it is built so that an AI agent can drive it while you keep the final say.

> payup is an independent, unofficial tool. It is not affiliated with, endorsed by, or supported by Xero. "Xero" is a trademark of Xero Limited. payup writes to your accounting records and emails your customers. Use it at your own risk; see the [MIT License](LICENSE).

## Install

From crates.io, with a Rust toolchain:

```sh
cargo install payup-cli --locked   # installs the `payup` binary
```

From source:

```sh
git clone https://github.com/paddo/payup && cd payup
cargo install --path . --locked --root ~/.local   # installs ~/.local/bin/payup
```

macOS and Linux; it does not build on Windows. The crate is `payup-cli`: `cargo install payup` installs a different tool. It has been run against an Australian Xero organisation only. Sales-tax fields that only US organisations use are not copied by `clone`, `add`, `reword` or `retax`.

## Set up

payup signs in with the PKCE flow. That flow works on Xero's free plan for an app that connects to your own organisation, and it needs no client secret.

1. Sign in at <https://developer.xero.com/app/manage> as a user of your organisation and choose **New app**.
2. Fill in the form:
   - **App name**: any name, for example `payup-cli`.
   - **Who will use the app?** Just my organisation.
   - **What are you building?** Mobile or desktop apps, or AI assistants (auth type: PKCE).
   - **Are you building this app for your own Xero organisation?** Yes.
   - **Company or application URL**: any https address of yours.
   - **Redirect URL**: `http://localhost:8917/callback` (exactly this; Xero does not accept `127.0.0.1`).
   - **Billing account country** and **plan**: the Free plan is enough.
3. Accept Xero's terms and create the app.
4. On the app's **Configuration** page, copy the **Client id**. It is not a secret.
5. Run `payup login`. It opens the page of your apps and asks for the client id; paste it, then approve the connection in the browser. A later `payup login` offers the stored client id, so you only press Enter.

payup then stores a refresh token in `~/.config/payup/credentials.json` (mode 0600). The sign-in lapses after 60 days without use; run `payup login` again then.

## Use

```sh
payup contacts "acme"                         # find a contact; the last field is its id
payup draft --to "Acme Pty Ltd" --prices exclusive --due 2027-01-31 \
  --number ACME-012 \
  --line "Consulting, December" 10 150 200 --line "Travel" 1 320.50 429
payup clone <invoice-id> --due 2027-02-28 --number ACME-013   # copy the contact and lines
payup add <invoice-id> --line "Parking" 1 18 429   # add a line at the end
payup reword <invoice-id> 2 "Travel to site"  # change one line's description
payup retax <invoice-id> 2 OUTPUT             # change one line's tax type
payup attach <invoice-id> timesheet.pdf       # the customer sees it on the online invoice
payup list --status draft
payup show <invoice-id>                       # lines, Xero's totals, attachments, recipients
payup spent 429 --from 2027-01-01             # costs in one account that you can pass on
payup send <invoice-id> --total 1815.00       # approve, then email from Xero
payup exclude "Acme Pty Ltd" someone@acme.example   # stop emailing one contact person
payup rename "Acme Pty Ltd" "Acme Holdings Pty Ltd"   # change a contact's name
payup void <invoice-id> --number ACME-012     # delete a draft, or void an approved invoice
```

Run `payup <command> --help` for the details.

- `draft`, `clone`, `add`, `reword`, `retax` and `attach` send nothing.
- `add`, `reword` and `retax` change a draft. With `--approved` they also change an approved invoice that has no payment or credit. The customer sees that change on the online invoice at once, but Xero does not email them; use `send --again` for that.
- `add` reads its unit prices with the invoice's own `Prices` setting, which `payup show` prints.
- `attach` refuses an invoice that is not a draft, because the customer can open an attachment on the online invoice at once.
- `--line` takes four values: description, quantity, unit price, account code. Repeat it for more lines.
- The account code is your Xero account for that line, so one invoice can mix income and a recovered expense.
- `--prices` says whether the unit prices include tax (`inclusive`, `exclusive` or `no-tax`).
- `--tax` sets one Xero tax type, for example `OUTPUT`, on every line of the command. Without it each line takes the default tax of its account, which can be wrong for an expense account on a sales invoice. `payup show` prints the tax type of each line.
- Xero calculates every amount. payup prints the subtotal, tax and total that Xero returns.
- `spent` lists each spend-money line that is coded to the account, from the `--from` date: date, contact, amount before tax, tax, Xero's line amount with Inclusive, Exclusive or NoTax in brackets, currency and description. It does not know which lines you have already invoiced; pick the date for that.
- `rename` takes the contact id or the contact's exact name. It refuses a search that finds the contact only through part of a name, a person's name or an email address.
- `void` deletes a draft and voids an approved invoice that has no payment or credit. It needs the invoice number as well as the id, and it stops when they do not match. A voided invoice stays in Xero as a record and cannot be restored; the customer is not told.

### Send

`payup send` does three things, in order: it approves a draft, asks Xero to email the invoice, and marks the invoice as sent. **An approved or emailed invoice cannot be taken back.** Read `payup show` first, then pass the total it printed as `--total`. `send` stops when Xero's total differs, so an invoice that changed after you read it does not go out.

Before it approves anything, `send` checks that the invoice is a sales invoice, that the contact has an email address, and that the invoice is not already marked as sent. `--again` skips that last check, to email an invoice again after a change. It never retries a request. After an error or a timeout the customer may already have the email: look at the invoice's history in Xero before you send again.

What Xero's API decides, and payup cannot change:

- **Recipients.** Xero emails the contact's primary address and every contact person marked "include in emails". `payup show` lists them. `payup exclude` switches one person off, permanently.
- **Wording.** Xero uses your organisation's default email template.
- **No copy to you.** The API has no "send me a copy" option. Use the Xero web app when you need one.
- **Sender.** Xero sends as the user who approved the sign-in.

## Limits

- One organisation. `payup login` refuses a sign-in that connects more than one; disconnect the extra organisation in the Xero developer portal (your app, Connection management) and sign in again.
- `clone` gives the new invoice today's exchange rate, not the rate of the invoice it copies.
- `payup list` shows the first page (100 invoices) and says so when there are more.
- Sales invoices only. payup refuses to approve, email or attach to a bill.
- `spent` reads spend-money transactions only. It does not show bills, refunds or manual journals.
- A sign-in from before `spent` existed lacks the scope to read bank transactions; run `payup login` again.
- The due date must be `YYYY-MM-DD`. The invoice date is the day you create the draft.
- Xero's free plan allows 1,000 API calls a day.

## For agents

[AGENTS.md](AGENTS.md) has the output contract and the rules an agent must follow, in particular: show the invoice and get a go-ahead before each `send`, and never retry a write.

Those rules are a convention, not a barrier. An agent that runs as you can read the stored sign-in, run `send` without asking, and attach any file that you can read. Give payup only to an agent that you would trust with your Xero login.

## Security

See [SECURITY.md](SECURITY.md). In short: the file in `~/.config/payup` is a live credential for your accounting data.

## License

[MIT](LICENSE)
