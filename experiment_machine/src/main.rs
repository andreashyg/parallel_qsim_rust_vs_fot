use clap::Parser;
use experiment_machine::config;
use experiment_machine::logging::init_tracing;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use tracing::info;

// pub mod logging;
// pub mod bash_utils;
// pub mod config;

#[derive(Parser, Debug)]
struct InputArgs {
    /// Path to experiment set config file
    #[arg(long)]
    pub experiment_set_config_file: PathBuf,
    /// Path to global config file
    #[arg(long)]
    pub global_config_file: PathBuf,
    /// Run all configured modules in order (the default mode).
    #[arg(long, conflicts_with_all = ["slurmrun_module", "reuse_module"])]
    pub run: bool,
    /// if true, gnu parallel is called with --resume, so that it will resume the run of the experiment set if it was interrupted.
    #[arg(long, default_value = "false")]
    pub resume: bool,
    /// if true, gnu parallel is called with --resume-failed, so that it will resume the run of the experiment set if it was interrupted or for failed jobs.
    #[arg(long, default_value = "false", conflicts_with = "resume")]
    pub resume_failed: bool,
    /// if true, the output logs will be appended instead of overwritten, and the output configs
    /// will saved with a timestamp instead of overwriting the previous ones.
    /// This is useful to rerun parts of an experiment set but keep the output logs from the
    /// untouched parts
    #[arg(
        long,
        default_value = "false",
        conflicts_with = "resume",
        conflicts_with = "resume_failed"
    )]
    pub overwrite_and_append: bool,
    /// Submit only the selected module as a Slurm array job.
    #[arg(long, conflicts_with = "reuse_module")]
    pub slurmrun_module: Option<String>,
    /// Skip this module after verifying that all its Slurm array tasks completed.
    #[arg(long, conflicts_with = "slurmrun_module")]
    pub reuse_module: Option<String>,
    /// Maximum number of Slurm array tasks to run concurrently.
    #[arg(long, requires = "slurmrun_module")]
    pub slurm_concurrency: Option<usize>,
    /// Additional argument to pass to sbatch, e.g. --sbatch-arg=--mem=32G.
    #[arg(long = "sbatch-arg", requires = "slurmrun_module")]
    pub sbatch_args: Vec<String>,
    /// Internal Slurm-array worker arguments.
    #[arg(long, hide = true, requires = "slurm_array_task_index")]
    pub slurm_array_task_module: Option<String>,
    #[arg(long, hide = true, requires = "slurm_array_task_module")]
    pub slurm_array_task_index: Option<usize>,
}

fn main() {
    let args = InputArgs::parse();

    assert!(
        args.slurm_concurrency.unwrap_or(1) > 0,
        "--slurm-concurrency must be greater than zero"
    );
    assert!(
        args.slurm_array_task_index.is_none() || args.slurmrun_module.is_none(),
        "Slurm array worker mode cannot submit another array"
    );

    // load global config
    let global_config: config::GlobalConfig = serde_yaml::from_reader(
        File::open(&args.global_config_file).expect("Failed to open global config file"),
    )
    .expect("Failed to parse global config file");

    //  load experiment set config
    let experiment_set_config: config::Config = serde_yaml::from_reader(
        File::open(&args.experiment_set_config_file)
            .expect("Failed to open experiment set config file"),
    )
    .expect("Failed to parse experiment set config file");

    // check that the experiment set name in the config file matches the file name of the config
    // file.
    // If this is not the case, it is likely that the output will be saved in the wrong directory,
    // possibly overwriting previous runs. This is a safety check to prevent that from happening.
    assert_eq!(
        experiment_set_config
            .get_expset_config_globals_parameter("experiment_set_name")
            .expect("Missing experiment_set_name in globals"),
        args.experiment_set_config_file
            .file_stem()
            .expect("Failed to get file stem of experiment set config file cla")
            .to_str()
            .expect("Failed to convert file stem of experiment set config to string"),
        "Experiment set name in config file does not match the file name"
    );

    experiment_set_config
        .assert_unique_module_ids()
        .expect("Failed to assert that module IDs are unique");

    let base_output_dir = experiment_set_config
        .get_expset_config_globals_parameter("base_output_dir")
        .expect("Missing base_output_dir in global config")
        .as_str()
        .expect("base_output_dir must be a string");

    let expset_name_str = experiment_set_config
        .get_expset_config_globals_parameter("experiment_set_name")
        .expect("Missing experiment_set_name in globals")
        .as_str()
        .expect("experiment_set_name must be a string");

    let mut global_log_file_path = PathBuf::from(
        &global_config
            .get_global_config_parameter("global_log_file_pattern")
            .expect("Missing global_log_file_pattern in global config")
            .as_str()
            .expect("global_log_file_pattern must be a string")
            .replace("{base_output_dir}", base_output_dir)
            .replace("{experiment_set_name}", expset_name_str),
    );

    let mut global_error_log_file_path = PathBuf::from(
        &global_config
            .get_global_config_parameter("global_error_log_file_pattern")
            .expect("Missing global_error_log_file_pattern in global config")
            .as_str()
            .expect("global_error_log_file_pattern must be a string")
            .replace("{base_output_dir}", base_output_dir)
            .replace("{experiment_set_name}", expset_name_str),
    );

    if let Some(task_index) = args.slurm_array_task_index {
        let job_id = std::env::var("SLURM_ARRAY_JOB_ID").unwrap_or_else(|_| "manual".to_string());
        let suffix = format!("slurm-{job_id}-{task_index}");
        global_log_file_path = append_path_suffix(&global_log_file_path, &suffix);
        global_error_log_file_path = append_path_suffix(&global_error_log_file_path, &suffix);
    }

    // initialize logging to the global log file and stdout/stderr
    let (_main_guard, _error_guard) = init_tracing(
        global_log_file_path,
        global_error_log_file_path,
        args.resume, // this will decide whether to append to the log files or overwrite them
        args.resume_failed,
        args.overwrite_and_append,
    );

    info!(
        "Loaded global config from {}",
        args.global_config_file.display()
    );

    info!(
        "Loaded experiment set config from {}",
        args.experiment_set_config_file.display()
    );

    let global_config_path = args.global_config_file.to_string_lossy();
    if let Some(module_id) = &args.slurm_array_task_module {
        let task_index = args
            .slurm_array_task_index
            .expect("Slurm array task index is required");
        let (completion_dir, fingerprint) = completion_directory(
            base_output_dir,
            expset_name_str,
            module_id,
            &args.experiment_set_config_file,
            &args.global_config_file,
        )
        .expect("Failed to determine module completion directory");
        experiment_set_config
            .run_module_array_task(&global_config, &global_config_path, module_id, task_index)
            .expect("Failed to run Slurm array task");
        write_completion_marker(&completion_dir, &fingerprint, task_index)
            .expect("Failed to write module completion marker");
    } else if let Some(module_id) = &args.slurmrun_module {
        submit_slurm_array(
            &experiment_set_config,
            &args,
            module_id,
            base_output_dir,
            expset_name_str,
        )
        .expect("Failed to submit Slurm array");
    } else {
        if args.run {
            info!("Explicit --run mode selected");
        }
        info!("********** Starting run of experiment set **********");
        if let Some(module_id) = &args.reuse_module {
            let combination_count = experiment_set_config
                .module_parameter_combination_count(module_id)
                .expect("Failed to determine module parameter combinations");
            let (completion_dir, fingerprint) = completion_directory(
                base_output_dir,
                expset_name_str,
                module_id,
                &args.experiment_set_config_file,
                &args.global_config_file,
            )
            .expect("Failed to determine module completion directory");
            verify_completion_markers(&completion_dir, &fingerprint, combination_count)
                .expect("Module output cannot be reused");
            experiment_set_config
                .run_all_modules_except(
                    &global_config,
                    &global_config_path,
                    args.resume,
                    args.resume_failed,
                    module_id,
                )
                .expect("Failed to run experiment set");
        } else {
            experiment_set_config
                .run_all_modules(
                    &global_config,
                    &global_config_path,
                    args.resume,
                    args.resume_failed,
                )
                .expect("Failed to run experiment set");
        }
        info!("********** Finished run of experiment set **********");
    }

    // Save a copy of the experiment set config and the global config to the output directory
    if args.slurm_array_task_index.is_none() {
        let output_expset_config_pattern = global_config
            .get_global_config_parameter("output_expset_config_pattern")
            .expect("Missing output_expset_config_pattern in global config")
            .as_str()
            .expect("output_expset_config_pattern must be a string");

        let output_experiment_set_config_path = PathBuf::from(
            global_config
                .replace_common_pattern(
                    &output_expset_config_pattern
                        .replace("{base_output_dir}", base_output_dir)
                        .replace("{experiment_set_name}", expset_name_str),
                )
                .expect("Failed to replace common pattern in output_expset_config_pattern"),
        );

        // when overwrite_and_append is true, we want to save the output config with an index so that
        // we don't overwrite previous runs.
        let output_experiment_set_config_path = if args.overwrite_and_append {
            // get smallest free index for the output config file, so that we don't overwrite previous runs
            let mut index = 1;
            while get_output_path_with_index(&output_experiment_set_config_path, index).exists() {
                index += 1;
            }
            get_output_path_with_index(&output_experiment_set_config_path, index)
        } else {
            // if we are not resuming (and not in overwrite_and_append mode), we want to delete any old
            // config files. The config file with no index is the one that will be overwritten, so we
            // don't need to delete it.But we need to delete the ones with an index.
            if !args.resume && !args.resume_failed {
                for index in 1.. {
                    let path =
                        get_output_path_with_index(&output_experiment_set_config_path, index);
                    if !path.exists() {
                        break;
                    }
                    std::fs::remove_file(&path).expect("Failed to remove old config file");
                }
            }

            output_experiment_set_config_path
        };

        let output_global_config_pattern = global_config
            .get_global_config_parameter("output_global_config_pattern")
            .expect("Missing output_global_config_pattern in global config")
            .as_str()
            .expect("output_global_config_pattern must be a string");

        let output_global_config_path = PathBuf::from(
            global_config
                .replace_common_pattern(
                    &output_global_config_pattern
                        .replace("{base_output_dir}", base_output_dir)
                        .replace("{experiment_set_name}", expset_name_str),
                )
                .expect("Failed to replace common pattern in output_global_config_pattern"),
        );
        let output_global_config_path = if args.overwrite_and_append {
            // get smallest free index for the output config file, so that we don't overwrite previous runs
            let mut index = 1;
            while get_output_path_with_index(&output_global_config_path, index).exists() {
                index += 1;
            }
            get_output_path_with_index(&output_global_config_path, index)
        } else {
            // if we are not resuming (and not in overwrite_and_append mode), we want to delete any old
            // config files. The config file with no index is the one that will be overwritten, so we
            // don't need to delete it.But we need to delete the ones with an index.
            if !args.resume && !args.resume_failed {
                for index in 1.. {
                    let path =
                        get_output_path_with_index(&output_experiment_set_config_path, index);
                    if !path.exists() {
                        break;
                    }
                    std::fs::remove_file(&path).expect("Failed to remove old config file");
                }
            }

            // since we are not in append mode, it is fine/desired to overwrite the existing file
            output_global_config_path
        };

        info!(
            "Saving copy of experiment set config to {}",
            output_experiment_set_config_path.display()
        );

        serde_yaml::to_writer(
            File::create(output_experiment_set_config_path)
                .expect("Failed to create output experiment set config file"),
            &experiment_set_config,
        )
        .expect("Failed to write output_experiment_set_config file");

        info!(
            "Saving copy of global config to {}",
            output_global_config_path.display()
        );

        serde_yaml::to_writer(
            File::create(output_global_config_path)
                .expect("Failed to create output global config file"),
            &global_config,
        )
        .expect("Failed to write output global config file");
    }
}

/// Returns a new PathBuf with the same path as `path`, but with the file stem modified to include
/// the given index.
fn get_output_path_with_index(path: &PathBuf, index: i32) -> PathBuf {
    path.with_file_name(format!(
        "{}_{}.{}",
        path.file_stem()
            .expect(&format!("Failed to get file stem of {}", path.display()))
            .to_str()
            .expect(&format!(
                "Failed to convert file stem of {} to str",
                path.display()
            )),
        index,
        path.extension()
            .expect(&format!("Failed to get extension of {}", path.display()))
            .to_str()
            .expect(&format!(
                "Failed to convert extension of {} to str",
                path.display()
            ))
    ))
}

fn append_path_suffix(path: &PathBuf, suffix: &str) -> PathBuf {
    path.with_file_name(format!(
        "{}.{suffix}",
        path.file_name()
            .expect("Log path must have a file name")
            .to_string_lossy()
    ))
}

fn submit_slurm_array(
    config: &config::Config,
    args: &InputArgs,
    module_id: &str,
    base_output_dir: &str,
    experiment_set_name: &str,
) -> Result<(), String> {
    use experiment_machine::bash_utils::shell_escape_single_quoted;

    let task_count = config.module_parameter_combination_count(module_id)?;
    let concurrency = args
        .slurm_concurrency
        .ok_or("--slurm-concurrency is required with --slurmrun-module")?;
    if concurrency == 0 {
        return Err("--slurm-concurrency must be greater than zero".to_string());
    }

    for argument in &args.sbatch_args {
        let option = argument.split('=').next().unwrap_or(argument);
        if matches!(
            option,
            "--array"
                | "-a"
                | "--chdir"
                | "-D"
                | "--output"
                | "-o"
                | "--error"
                | "-e"
                | "--wrap"
                | "--export"
        ) {
            return Err(format!(
                "Do not pass {option} with --sbatch-arg; experiment_machine sets it"
            ));
        }
    }

    let working_directory = std::env::current_dir()
        .map_err(|error| format!("Failed to get current directory: {error}"))?;
    let executable = std::env::current_exe()
        .map_err(|error| format!("Failed to locate experiment_machine executable: {error}"))?;
    let experiment_config = args
        .experiment_set_config_file
        .canonicalize()
        .map_err(|error| format!("Failed to resolve experiment config path: {error}"))?;
    let global_config = args
        .global_config_file
        .canonicalize()
        .map_err(|error| format!("Failed to resolve global config path: {error}"))?;

    match config.module_script_type(module_id)?.as_str() {
        "rust" => {
            let status = Command::new("cargo")
                .args(["build", "--release", "--bins"])
                .current_dir(&working_directory)
                .status()
                .map_err(|error| format!("Failed to build Rust binaries: {error}"))?;
            if !status.success() {
                return Err(format!("Rust binary build failed with status {status}"));
            }
        }
        "java" => {
            let status = Command::new("./java_matsim/mvnw")
                .args(["-f", "./java_matsim/pom.xml", "-DskipTests", "package"])
                .current_dir(&working_directory)
                .status()
                .map_err(|error| format!("Failed to build Java binaries: {error}"))?;
            if !status.success() {
                return Err(format!("Java binary build failed with status {status}"));
            }
        }
        _ => {}
    }

    let (completion_dir, fingerprint) = completion_directory(
        base_output_dir,
        experiment_set_name,
        module_id,
        &experiment_config,
        &global_config,
    )?;
    fs::create_dir_all(&completion_dir)
        .map_err(|error| format!("Failed to create module completion directory: {error}"))?;
    for task_index in 0..task_count {
        let marker = completion_marker_path(&completion_dir, task_index);
        match fs::remove_file(&marker) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Failed to remove old module completion marker {}: {error}",
                    marker.display()
                ));
            }
        }
    }

    let log_dir = PathBuf::from(base_output_dir)
        .join(experiment_set_name)
        .join("slurm_logs")
        .join(safe_path_component(module_id));
    fs::create_dir_all(&log_dir)
        .map_err(|error| format!("Failed to create Slurm log directory: {error}"))?;

    let wrap = format!(
        "{} --experiment-set-config-file {} --global-config-file {} \
         --slurm-array-task-module {} --slurm-array-task-index \"$SLURM_ARRAY_TASK_ID\"",
        shell_escape_single_quoted(&executable.to_string_lossy()),
        shell_escape_single_quoted(&experiment_config.to_string_lossy()),
        shell_escape_single_quoted(&global_config.to_string_lossy()),
        shell_escape_single_quoted(module_id),
    );
    let array_spec = format!("0-{}%{concurrency}", task_count - 1);
    let output_pattern = log_dir.join("%A_%a.out");
    let error_pattern = log_dir.join("%A_%a.err");

    let mut command = Command::new("sbatch");
    command
        .arg(format!("--array={array_spec}"))
        .arg(format!("--chdir={}", working_directory.display()))
        .arg(format!("--output={}", output_pattern.display()))
        .arg(format!("--error={}", error_pattern.display()));
    command.args(&args.sbatch_args);
    command.arg("--wrap").arg(wrap);

    let status = command
        .status()
        .map_err(|error| format!("Failed to execute sbatch: {error}"))?;
    if !status.success() {
        return Err(format!("sbatch failed with status {status}"));
    }

    info!(
        "Submitted module '{module_id}' as a Slurm array with {task_count} tasks \
         (concurrency limit {concurrency}); completion fingerprint {fingerprint}"
    );
    Ok(())
}

fn completion_directory(
    base_output_dir: &str,
    experiment_set_name: &str,
    module_id: &str,
    experiment_config_path: &PathBuf,
    global_config_path: &PathBuf,
) -> Result<(PathBuf, String), String> {
    let experiment_config = fs::read(experiment_config_path).map_err(|error| {
        format!(
            "Failed to read experiment config {}: {error}",
            experiment_config_path.display()
        )
    })?;
    let global_config = fs::read(global_config_path).map_err(|error| {
        format!(
            "Failed to read global config {}: {error}",
            global_config_path.display()
        )
    })?;
    let fingerprint =
        stable_fingerprint(&[module_id.as_bytes(), &experiment_config, &global_config]);
    let directory = PathBuf::from(base_output_dir)
        .join(".experiment_machine")
        .join(safe_path_component(experiment_set_name))
        .join(safe_path_component(module_id))
        .join(&fingerprint);
    Ok((directory, fingerprint))
}

fn stable_fingerprint(parts: &[&[u8]]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for part in parts {
        for byte in part.iter().copied().chain(std::iter::once(0xff)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    }
    format!("{hash:016x}")
}

fn safe_path_component(value: &str) -> String {
    let safe = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if safe.is_empty() || safe == "." || safe == ".." {
        format!("id-{}", stable_fingerprint(&[value.as_bytes()]))
    } else {
        safe
    }
}

fn completion_marker_path(directory: &std::path::Path, task_index: usize) -> PathBuf {
    directory.join(format!("task-{task_index}.success"))
}

fn write_completion_marker(
    directory: &std::path::Path,
    fingerprint: &str,
    task_index: usize,
) -> Result<(), String> {
    fs::create_dir_all(directory)
        .map_err(|error| format!("Failed to create completion directory: {error}"))?;
    let marker = completion_marker_path(directory, task_index);
    let temporary_marker = directory.join(format!("task-{task_index}.tmp-{}", std::process::id()));
    let mut file = File::create(&temporary_marker)
        .map_err(|error| format!("Failed to create temporary completion marker: {error}"))?;
    writeln!(file, "{fingerprint}:{task_index}")
        .map_err(|error| format!("Failed to write completion marker: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("Failed to sync completion marker: {error}"))?;
    fs::rename(&temporary_marker, &marker)
        .map_err(|error| format!("Failed to publish completion marker: {error}"))
}

fn verify_completion_markers(
    directory: &std::path::Path,
    fingerprint: &str,
    task_count: usize,
) -> Result<(), String> {
    for task_index in 0..task_count {
        let marker = completion_marker_path(directory, task_index);
        let contents = fs::read_to_string(&marker).map_err(|error| {
            format!(
                "Module completion marker for task {task_index} is missing or unreadable: {error}"
            )
        })?;
        if contents.trim() != format!("{fingerprint}:{task_index}") {
            return Err(format!(
                "Module completion marker for task {task_index} does not match the current configuration"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_requires_a_success_marker_for_every_array_task() {
        let directory =
            std::env::temp_dir().join(format!("experiment-machine-markers-{}", std::process::id()));
        fs::create_dir(&directory).expect("Failed to create test marker directory");

        write_completion_marker(&directory, "fingerprint", 0)
            .expect("Failed to write first test completion marker");
        assert!(verify_completion_markers(&directory, "fingerprint", 2).is_err());

        write_completion_marker(&directory, "fingerprint", 1)
            .expect("Failed to write second test completion marker");
        assert!(verify_completion_markers(&directory, "fingerprint", 2).is_ok());
        assert!(verify_completion_markers(&directory, "different-config", 2).is_err());

        fs::remove_dir_all(directory).expect("Failed to remove test marker directory");
    }
}
