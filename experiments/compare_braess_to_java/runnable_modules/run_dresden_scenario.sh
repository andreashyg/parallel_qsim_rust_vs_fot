#!/bin/bash

set -uo pipefail

source "${SCRIPT_DIR}/../failure_handling.sh"

# function to run a single experiment case.
run_dresden_experiment_case() {
  local beta="$1"
  local _java_seed_index="$2" # not used in this module
  local rust_seed="$3"
  local global_config_path="$4"
  local experiment_set_name="$5"
  local base_output_dir="$6"
  local delete_output_dir_if_existing="$7"
  local num_iterations="$8"
  local sample_size="${9}"
  local num_parts="${10}"
  local bin_size="${11}"
  local multiply_bin_size_by_one_over_beta="${12}"
  local upscale_population_by="${13}"

  echo "Running rust simulation with parameters: beta=${beta}, rust_seed=${rust_seed}, num_iterations=${num_iterations}, sample_size=${sample_size}, num_parts=${num_parts}, upscale_population_by=${upscale_population_by}"

  local delete_output_dir_arg=()
  if [ "$delete_output_dir_if_existing" = true ]; then
    delete_output_dir_arg=(--delete-output-dir-if-existing)
  fi

  local multiply_bin_size_by_one_over_beta_arg=()
  if [ "$multiply_bin_size_by_one_over_beta" = true ]; then
    multiply_bin_size_by_one_over_beta_arg=(--multiply-bin-size-by-one-over-beta)
  fi

  # Run the Rust simulation; failures are reported but do not stop the batch.
  if ! ./target/release/run_simplified_dresden \
    --beta "$beta" \
    --use-random-seed "$rust_seed" \
    --experiment-set-name "$experiment_set_name" \
    --base-output-dir "$base_output_dir" \
    --iterations "$num_iterations" \
    --global-config-path "$global_config_path" \
    --sample-size "$sample_size" \
    --num-parts "$num_parts" \
    --bin-size "$bin_size" \
    --upscale-population-by "$upscale_population_by" \
    "${multiply_bin_size_by_one_over_beta_arg[@]}" \
    "${delete_output_dir_arg[@]}"
  then
    echo "Experiment failed, continuing with next case." >&2
    # Record the failure with the appropriate parameters. Will append to the failure log file if specified (in the
    # global environment variable FAILURE_LOG_FILE).
    record_failure experiment "deprecated" "$beta" "not_used_here" "$rust_seed"
    return 1
  fi

  return 0
}

export -f run_dresden_experiment_case

