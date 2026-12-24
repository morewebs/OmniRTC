set -o pipefail; for i in $(seq 8); do cargo test -p omnirtc-sfu with_nothing_resent_parity 2>&1 | grep -E "test result: |frozen_pct" | grep -vE " 0 passed; 0 failed" | cut -c1-400; done; true
