# Azure fleet driver

- `azure-run-rust.sh`: the staging fleet test on 3 Azure VMs (12 Rust nodes): sends the node binary
  and model, indexes, starts the nodes, runs `e2e/multinode` tests B-F, collects the results and
  always deallocates. Settings are in its header.
- `build-portable-node.sh`: builds a node binary for glibc 2.39 (Ubuntu 24.04) in a container; the
  command is in its header.

Record only: the VMs and the staging accounts the driver reuses have been deleted, so it does not run
as is. Logs and known_hosts go to `LAB_ROOT` (default `~/swarm-router-lab`), outside the repo.
