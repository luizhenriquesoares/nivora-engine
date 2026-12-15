#!/bin/sh
# Run from the repository root with llvm-profdata matching rustc.
set -eu
input=${1:?pass an absolute calibration LAZ path}
scratch=${2:?pass a fresh absolute scratch directory}
case "$scratch" in /*) ;; *) echo "scratch must be absolute" >&2; exit 2;; esac
prof=${LLVM_PROFDATA:-llvm-profdata}
mkdir "$scratch" "$scratch/raw"
export CARGO_TARGET_DIR="$scratch/target"
export RUSTFLAGS="-C target-cpu=native -Cprofile-generate=$scratch/raw"
cargo build --release --locked
"$CARGO_TARGET_DIR/release/nivora" convert "$input" --wkt benchmark/25831.wkt --threads 10 -o "$scratch/calibration.copc.laz"
"$prof" merge -o "$scratch/tuned.profdata" "$scratch"/raw/*
export RUSTFLAGS="-C target-cpu=native -Cprofile-use=$scratch/tuned.profdata"
cargo build --release --locked
cp "$CARGO_TARGET_DIR/release/nivora" "$scratch/nivora"
