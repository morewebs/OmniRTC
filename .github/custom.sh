cargo test --release -p omnirtc-sfu --lib the_large_camera_picture_returns -- --nocapture 2>&1 | grep -E "HIGH|test result|error" | tail -30
