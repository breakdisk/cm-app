# Per-product gateway routing (ADR-0009)

Every gateway is the same `services/api-gateway` binary; only its routing differs.

| File | Gateway | Notes |
|---|---|---|
| `logistics.routes.toml` | `logistics.api.cargomarket.net` | Verbatim copy of the built-in table. Setting it changes nothing. |
| `omnideliv.routes.toml` | `omnideliv.api.cargomarket.net` | `/v1/omnideliv`, `/v1/auth`, `/v1/field-ops` only; everything else 404s. |

Select a file with `GATEWAY__ROUTES_FILE=/path/to/routes.toml`. Unset or empty means
the built-in LogisticOS table (identical to the pre-config `resolve_upstream` chain,
pinned by `services/api-gateway/tests/routing_golden.rs`).

- `upstream` is a **name** (`order_intake`, `field_ops`, ...), the `[services]` field minus `_url`.
  URLs still come from `SERVICES__*_URL`; the file never holds URLs or secrets.
- Matching is raw `starts_with` (no segment boundary), exactly like the old chain.
  End a prefix with `/` for a boundary.
- File order is irrelevant: suffix rules first, then longest prefix, then lexicographic.
- `/v1/internal*` and `/internal/` paths are always refused.
- Boot fails on: unreadable/invalid TOML, unknown field, empty/non-absolute prefix, unknown upstream,
  duplicate (prefix, suffix), or zero routes.
- Both files are loaded by unit tests; `logistics.routes.toml` is asserted rule-for-rule equal to the
  built-in default, so edit the table in `src/proxy/routes.rs` and the file together.
- The gateway still requires every non-optional `SERVICES__*_URL` to be set, even if the routes file
  never uses it.
