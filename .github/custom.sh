for i in $(seq 60); do cargo test --release -q -p omnirtc-sfu --lib copies_of_voice_that 2>&1 | grep -E "test result: (ok\. 1|FAILED. 0)" | cut -c1-30; done | sort | uniq -c
