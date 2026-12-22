# Neighborhood store delivery, end to end

Runs identity, carrier, dispatch, hub-ops, driver-ops, payments and order-intake
over real HTTP and Kafka and walks the store chain.

Needs Docker, a running PostGIS container (`E2E_PG_CONTAINER`, default
`los-sdd-postgis`; `E2E_PG_PORT`, default 55432) and the debug binaries of the
seven services:

    cargo build -p logisticos-identity -p logisticos-carrier -p logisticos-dispatch \
      -p logisticos-hub-ops -p logisticos-driver-ops -p logisticos-payments -p logisticos-order-intake
    python scripts/e2e/store-delivery/run.py

`CARGO_TARGET_DIR` points it at another target directory. It creates `los-e2e-*`
containers and `e2e_*` databases and removes them on exit (`E2E_KEEP=1` keeps them).

State: only setup passes so far. The parcel chain is unproven; assigning a parcel
to a store answered 404 on the first run because the runner used a wrong path
(fixed since, not rerun).
