use crate::bash_utils;
use crate::bash_utils::BashFunction;
use matsim_rust::simulation::config::OverwriteFiles;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::collections::HashMap;
use std::fmt::Debug;

#[derive(Debug, Deserialize, Serialize)]
pub struct GlobalConfig {
    pub global_parameters: HashMap<String, Value>,
}

impl GlobalConfig {
    pub fn get_global_config_parameter<'a>(&self, key: &str) -> Result<&Value, String> {
        if let Some(value) = self.global_parameters.get(key) {
            return Ok(value);
        }
        Err(format!(
            "Global parameter '{}' not found in global config.",
            key
        ))
    }

    pub fn try_get_global_config_parameter_as_str(&self, key: &str) -> Result<&str, String> {
        let value = self.get_global_config_parameter(key)?;
        value
            .as_str()
            .ok_or_else(|| format!("Global parameter '{}' should be a string", key))
    }

    pub fn replace_common_pattern(&self, pattern: &str) -> Result<String, String> {
        if pattern.contains("{common_output_from_runs_pattern}") {
            let actual_pattern = self
                .get_global_config_parameter("common_output_from_runs_pattern")?
                .as_str()
                .ok_or_else(|| "common_output_from_runs_pattern must be a string".to_string())?;

            // Replace the pattern with the actual common output path
            Ok(pattern.replace("{common_output_from_runs_pattern}", actual_pattern))
        } else if pattern.contains("{common_extracted_data_pattern}") {
            let actual_pattern = self
                .get_global_config_parameter("common_extracted_data_pattern")?
                .as_str()
                .ok_or_else(|| "common_extracted_data_pattern must be a string".to_string())?;

            // Replace the pattern with the actual common input path
            Ok(pattern.replace("{common_extracted_data_pattern}", actual_pattern))
        } else if pattern.contains("{common_plots_pattern}") {
            let actual_pattern = self
                .get_global_config_parameter("common_plots_pattern")?
                .as_str()
                .ok_or_else(|| "common_plots_pattern must be a string".to_string())?;

            // Replace the pattern with the actual common input path
            Ok(pattern.replace("{common_plots_pattern}", actual_pattern))
        } else if pattern.contains("{original_dir_to_read_from}") {
            let actual_pattern = self
                .get_global_config_parameter("original_dir_to_read_from")?
                .as_str()
                .ok_or_else(|| "original_dir_to_read_from must be a string".to_string())?;
            Ok(pattern.replace("{original_dir_to_read_from}", actual_pattern))
        } else {
            // If no known pattern is found, return the original pattern
            Ok(pattern.to_string())
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Config {
    globals: Option<HashMap<String, Value>>,
    param_sweep: HashMap<String, Vec<Value>>,
    modules: Vec<ModuleConfigEntry>,
}

#[derive(Debug, Serialize)]
pub struct ModuleConfigEntry {
    pub module_id: String,
    pub module: Box<dyn Module>,
}
impl ModuleConfigEntry {
    pub fn new(module_id: String, module: Box<dyn Module>) -> Self {
        Self { module_id, module }
    }

    pub fn run_with_module_id(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
        global_config_path: &str,
        resume: bool,
        resume_failed: bool,
        array_task_index: Option<usize>,
    ) -> Result<(), String> {
        self.module.run(
            config,
            global_config,
            global_config_path,
            &self.module_id,
            resume,
            resume_failed,
            array_task_index,
        )
    }
}

impl<'de> Deserialize<'de> for ModuleConfigEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let mapping = value
            .as_mapping()
            .ok_or_else(|| de::Error::custom("Each module entry must be a map with one key"))?;
        eprintln!(
            "Deserializing ModuleConfigEntry from mapping: {:?}",
            mapping
        );
        if mapping.len() != 1 {
            return Err(de::Error::custom(
                "Each module entry must contain exactly one key (the module_id)",
            ));
        }

        let (module_id_value, module_value) = mapping
            .iter()
            .next()
            .ok_or_else(|| de::Error::custom("Missing module entry"))?;

        let module_id = module_id_value
            .as_str()
            .ok_or_else(|| de::Error::custom("module_id must be a string"))?
            .to_string();

        let module = <Box<dyn Module>>::deserialize(module_value.clone())
            .map_err(|err| de::Error::custom(format!("Failed to deserialize module: {err}")))?;

        Ok(Self { module_id, module })
    }
}

impl Config {
    /// Assert that all module IDs in the config are unique.
    pub fn assert_unique_module_ids(&self) -> Result<(), String> {
        let mut seen_ids = std::collections::HashSet::new();
        for module_entry in &self.modules {
            if !seen_ids.insert(&module_entry.module_id) {
                return Err(format!(
                    "Duplicate module_id found: {}",
                    module_entry.module_id
                ));
            }
        }
        Ok(())
    }
    pub fn get_expset_config_globals_parameter(&self, key: &str) -> Result<&Value, String> {
        // if key exists in (per experiment set) globals, return that value
        if let Some(globals) = &self.globals {
            if let Some(value) = globals.get(key) {
                return Ok(value);
            }
        }
        Err(format!(
            "Global parameter '{}' not found in experiment set config.",
            key
        ))
    }

    pub(crate) fn get_expset_config_param_sweep_parameter(
        &self,
        key: &str,
    ) -> Result<&Vec<Value>, String> {
        self.param_sweep
            .get(key)
            .ok_or_else(|| format!("Missing param_sweep key: {key}"))
    }

    /// Generates a bash array declaration for a given key in config.param_sweep
    pub(crate) fn get_sweep_array_decl(&self, key: &str, var_name: &str) -> Result<String, String> {
        let values = self.get_expset_config_param_sweep_parameter(key)?;

        if values.is_empty() {
            return Err(format!("param_sweep.{key} must not be empty"));
        }

        let atoms: Result<Vec<_>, _> = values
            .iter()
            .map(bash_utils::yaml_value_as_shell_atom)
            .collect();
        Ok(format!("{var_name}=({})", atoms?.join(" ")))
    }

    pub fn run_all_modules(
        &self,
        global_config: &GlobalConfig,
        global_config_path: &str,
        resume: bool,
        resume_failed: bool,
    ) -> Result<(), String> {
        // Run all modules.
        for module_entry in &self.modules {
            module_entry.run_with_module_id(
                self,
                global_config,
                global_config_path,
                resume,
                resume_failed,
                None,
            )?;
        }
        Ok(())
    }

    pub fn run_all_modules_except(
        &self,
        global_config: &GlobalConfig,
        global_config_path: &str,
        resume: bool,
        resume_failed: bool,
        skipped_module_id: &str,
    ) -> Result<(), String> {
        for module_entry in &self.modules {
            if module_entry.module_id != skipped_module_id {
                module_entry.run_with_module_id(
                    self,
                    global_config,
                    global_config_path,
                    resume,
                    resume_failed,
                    None,
                )?;
            }
        }
        Ok(())
    }

    pub fn module_parameter_combination_count(&self, module_id: &str) -> Result<usize, String> {
        let module_entry = self.module_entry(module_id)?;
        let sweeps = self.effective_module_sweeps(module_entry.module.as_ref())?;
        sweeps.iter().try_fold(1usize, |count, values| {
            count
                .checked_mul(values.len())
                .ok_or_else(|| "Parameter sweep has too many combinations".to_string())
        })
    }

    pub fn run_module_array_task(
        &self,
        global_config: &GlobalConfig,
        global_config_path: &str,
        module_id: &str,
        task_index: usize,
    ) -> Result<(), String> {
        let module_entry = self.module_entry(module_id)?;
        let combination_count = self.module_parameter_combination_count(module_id)?;
        if task_index >= combination_count {
            return Err(format!(
                "Array task index {task_index} is out of range for module '{module_id}' \
                 with {combination_count} parameter combinations"
            ));
        }
        module_entry.run_with_module_id(
            self,
            global_config,
            global_config_path,
            false,
            false,
            Some(task_index),
        )
    }

    pub fn module_script_type(&self, module_id: &str) -> Result<String, String> {
        Ok(self
            .module_entry(module_id)?
            .module
            .get_bash_function()
            .script_type()
            .to_string())
    }

    fn module_entry(&self, module_id: &str) -> Result<&ModuleConfigEntry, String> {
        self.modules
            .iter()
            .find(|entry| entry.module_id == module_id)
            .ok_or_else(|| format!("No module with id '{module_id}' exists in the config"))
    }

    fn effective_module_sweeps(&self, module: &dyn Module) -> Result<[Vec<Value>; 3], String> {
        let overwrites = module.get_param_sweep_overwrites().unwrap_or_default();
        ["betas", "read_from_random_seed_indices", "use_random_seeds"]
            .map(|key| {
                let values = overwrites.get(key).cloned().map(Ok).unwrap_or_else(|| {
                    self.get_expset_config_param_sweep_parameter(key).cloned()
                })?;
                if values.is_empty() {
                    return Err(format!("param_sweep.{key} must not be empty"));
                }
                Ok(values)
            })
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(|_| "Expected exactly three parameter sweep dimensions".to_string())
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum SeedsToAvgOver {
    UseRandomSeeds,
    ReadFromRandomSeedIndices,
}

impl SeedsToAvgOver {
    /// Get the name of the param sweep field containing the seeds to avg over/use.
    fn get_seeds_to_use_field_name(&self) -> &str {
        match self {
            SeedsToAvgOver::UseRandomSeeds => "use_random_seeds",
            SeedsToAvgOver::ReadFromRandomSeedIndices => "read_from_random_seed_indices",
        }
    }

    /// Get the seeds written in the param_sweep field in the config as a space separated string.
    /// Specifically, the seeds written in the field corresponding to the variant of this enum.
    fn get_seeds_to_use_as_str(&self, config: &Config) -> Result<String, String> {
        // this is the name of the param sweep values that will be read and then passed as an extra
        // argument (so that a module can, e.g., average over all those seeds itself)
        let seeds_to_use_field_name = self.get_seeds_to_use_field_name();

        // get the seeds to use, which will be passed as an extra argument
        let seeds_to_use_atoms: Result<Vec<_>, _> = config
            .param_sweep
            .get(seeds_to_use_field_name)
            .ok_or(format!(
                "{} must be set in param_sweep for PlotTtAndSdAvgdOverSeeds module when averaging over use random seeds",
                seeds_to_use_field_name))?
            .iter()
            .map(bash_utils::yaml_value_as_shell_atom)
            .collect();

        Ok(seeds_to_use_atoms?.join(" "))
    }

    /// Get an overwrite replacing the param sweep field for the seeds to avg over/use with a
    /// single value (given as an argument to this function).
    /// Motivation: The param sweep seeds are passed as an extra argument, for example,
    /// since a module might average over all those seeds itself. Therefore, we overwrite that
    /// param sweep field with a single value like "AvgOverAll" or "UseAll", so that the
    /// module is only called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(
        &self,
        name_for_param_sweep_overwrite: &str,
    ) -> HashMap<String, Vec<Value>> {
        // this is the name of the param sweep values that will be replaced
        // by a value such as "AvgOverAll" or "UseAll" in the actual param sweep
        let seeds_to_use_field_name = self.get_seeds_to_use_field_name();

        // as the seeds to use are passed as an extra argument (for example, since a
        // module might average over all those seeds itself), that module should only be
        // called once per cartesian product of the other parameters. Therefore, we overwrite
        // the param_sweep field for those seeds to a single value like "AvgOverAll" or
        // "UseAll".
        HashMap::from_iter([(
            seeds_to_use_field_name.to_string(),
            vec![Value::String(name_for_param_sweep_overwrite.to_string())],
        )])
    }
}

#[typetag::serde(tag = "type")]
pub trait Module: Debug {
    /// Run the module, given the config and global_config.
    /// The default implementation is to run the bash function for the module in parallel for all
    /// combinations of the parameter sweep. This will respect the resume and resume_failed flags,
    /// and will also pass any extra string arguments and param sweep overwrites defined by the
    /// module in the corresponding trait methods.
    fn run(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
        global_config_path: &str,
        module_id: &str,
        resume: bool,
        resume_failed: bool,
        array_task_index: Option<usize>,
    ) -> Result<(), String> {
        // The function to be run
        let bash_function = self.get_bash_function();

        bash_function.run_for_cartprod_in_parallel(
            config,
            global_config_path,
            self,
            module_id,
            resume,
            resume_failed,
            self.get_extra_str_args(config, global_config)?, // is None by default
            self.get_param_sweep_overwrites(),               // also None by default
            array_task_index,
        )
    }

    /// Get the bash function that should be run for this module.
    fn get_bash_function(&self) -> BashFunction;

    /// get optional extra string arguments to pass to the bash function, which are not part of the
    /// cartesian product of the parameter sweep
    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        Ok(None)
    }

    /// Modules can overwrite param sweep overwrite values. For example, a module that only concerns
    /// the input data might not depend on use_random_seed, or a plotting function will be called
    /// only once but iterate through all use_random_seeds itself. Such modules will then overwrite
    /// the param sweep value for use_random_seed to be a single value (e.g. None or AvgOverAll),
    /// so that the bash function is only called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        None
    }

    /// Get a (expset) global parameter, or an overwrite if it exists.
    /// Does *not* read the global config, but just the global parameters of the experiment set
    /// specific config.
    fn get_expset_config_global_parameter_or_overwrite(
        &self,
        config: &Config,
        param_name: &str,
    ) -> Result<Value, String> {
        if let Some(overwrites) = &self.get_expset_config_overwrites() {
            if let Some(value) = overwrites.get(param_name) {
                return Ok(value.clone());
            }
        }
        config
            .get_expset_config_globals_parameter(param_name)
            .cloned()
    }

    /// Some modules may have the possibility to get overwrites for global parameters. The modules
    /// need to implement where they get them from (typically, a field self.overwrites).
    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>>;
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunRustBasedOnJavaOutput {
    pub overwrite_mode: OverwriteFiles,
    pub pop_to_use_as_input_pattern: String,
    pub overwrites: Option<HashMap<String, Value>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunManyRustItersBasedOnJavaOutput {
    pub overwrite_mode: OverwriteFiles,
    pub pop_to_use_as_input_pattern: String,
    pub overwrites: Option<HashMap<String, Value>>,
    pub iterations: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunDresdenScenario {
    pub overwrite_mode: OverwriteFiles,
    pub overwrites: Option<HashMap<String, Value>>,
    pub iterations: usize,
    pub sample_size: f64,
    pub num_parts: usize,
    pub bin_size: f64,
    pub multiply_bin_size_by_one_over_beta: bool,
    pub upscale_population_by: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct RunJavaSingleIterBasedOnJavaOutput {
    pub overwrite_mode: OverwriteFiles,
    pub pop_to_use_as_input_pattern: String,
    pub original_output_config_pattern: String,
    pub overwrites: Option<HashMap<String, Value>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ExtractMeasurementsFromEvents {
    pub input_file_stem_pattern: Option<String>,
    pub input_file_format: Option<String>,
    // overwrite global parameters by putting them in this hashmap
    pub overwrites: Option<HashMap<String, Value>>,
    pub num_parts: Option<usize>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ExtractAvgLinkTravelTimeFromEvents {
    pub input_file_stem_pattern: Option<String>,
    pub input_file_format: Option<String>,
    // overwrite global parameters by putting them in this hashmap
    pub overwrites: Option<HashMap<String, Value>>,
    pub num_parts: Option<usize>,
    pub bin_size: f64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AddDummyCoordinatesToEvents {
    pub input_file_pattern: Option<String>,
    pub output_file_pattern: Option<String>,
    pub overwrites: Option<HashMap<String, Value>>,
}

/// This module is used to prepare the original population for the experiments. It replaces the
/// activity times in the population with times from separate population files, and it adds
/// access/egress legs before and after the main leg.
#[derive(Debug, Deserialize, Serialize)]
pub struct PrepareOriginalPopulation {
    pub pop_to_be_changed_pattern: Option<String>,
    pub pop_with_correct_activity_times_pattern: Option<String>,
    pub vehicle_file_pattern: Option<String>,
    pub skip_if_existing: bool,
    pub add_access_egress_legs_if_necessary: bool,
    pub output_file_pattern: String,
    pub overwrites: Option<HashMap<String, Value>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdPerSeed {
    pub overwrites: Option<HashMap<String, Value>>,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdDiffPerSeed {
    pub overwrites: Option<HashMap<String, Value>>,
    pub secondary_input_tt_csv_path_pattern: Option<String>,
    pub secondary_input_sd_csv_path_pattern: Option<String>,
    pub minus_what: String,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdAvgdOverSeeds {
    pub overwrites: Option<HashMap<String, Value>>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdAvgdOverSeedsDiff {
    pub overwrites: Option<HashMap<String, Value>>,
    pub secondary_input_tt_csv_path_pattern: Option<String>,
    pub secondary_input_sd_csv_path_pattern: Option<String>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub minus_what: String,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdDeviationToNashBoxplotsOverBeta {
    pub overwrites: Option<HashMap<String, Value>>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdDeviationToNashScatterplotsOverBeta {
    pub overwrites: Option<HashMap<String, Value>>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdDeviationToDiffRunBoxplotsOverBeta {
    pub overwrites: Option<HashMap<String, Value>>,
    pub secondary_input_tt_csv_path_pattern: Option<String>,
    pub secondary_input_sd_csv_path_pattern: Option<String>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub which_deviation: String,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotLinkTravelTimeDeviationToSpecificRunBoxplot {
    pub overwrites: Option<HashMap<String, Value>>,
    pub secondary_input_tt_csv_path_pattern: Option<String>,
    pub which_deviation: String,
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlotTtAndSdDeviationToDiffRunScatterplotsOverBeta {
    pub overwrites: Option<HashMap<String, Value>>,
    pub secondary_input_tt_csv_path_pattern: Option<String>,
    pub secondary_input_sd_csv_path_pattern: Option<String>,
    pub seeds_to_avg_over: SeedsToAvgOver,
    pub which_deviation: String,
    pub sd_ylims: [f64; 2],
    pub tt_ylims: [f64; 2],
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ReformatOriginalExtractedMeasurements {
    pub original_tt_tsv_file_pattern: Option<String>,
    pub original_sd_tsv_file_pattern: Option<String>,
    pub overwrites: Option<HashMap<String, Value>>,
}

fn get_delete_output_dir_if_existing_extra_str_arg(overwrite_mode: OverwriteFiles) -> String {
    let delete_output_dir_if_existing = match overwrite_mode {
        OverwriteFiles::DeleteDirectoryIfExists => "true".to_string(),
        OverwriteFiles::OverwriteExistingFiles => {
            panic!(
                "OverwriteExistingFiles mode is not supported. Use DeleteDirectoryIfExists or FailIfDirectoryExists instead."
            )
        }
        OverwriteFiles::FailIfDirectoryExists => "false".to_string(),
    };
    delete_output_dir_if_existing
}

fn get_betas_to_use_as_space_sep_str(config: &Config) -> Result<String, String> {
    Ok(config
        .param_sweep
        .get("betas")
        .ok_or(
            "betas must be set in param_sweep for PlotTtAndSdDeviationScatterplotsOverBeta module",
        )?
        .iter()
        .map(bash_utils::yaml_value_as_shell_atom)
        .collect::<Result<Vec<_>, _>>()?
        .join(" "))
}

/// helper function to get the tt and sd csv path pattern from the module's overwrites if existing,
/// otherwise from the *experiment set specific* config.
/// Will replace placeholders {common_output_from_runs_pattern}, {common_extracted_data_pattern},
/// {common_plots_pattern} and {original_dir_to_read_from} in the path patterns, by reading those
/// from the *global* config.
fn get_tt_and_sd_csv_path_patterns(
    config: &Config,
    global_config: &GlobalConfig,
    module: &dyn Module,
) -> Result<(String, String, String, String), String> {
    // gets the tt_csv_path_pattern and sd_csv_path_pattern from the expset-configs globals, or
    // from the module's overwrites, if existing.
    // Then, replaces the placeholders {common_output_from_runs_pattern}, {common_extracted_data_pattern},
    // {common_plots_pattern} and {original_dir_to_read_from} in the path patterns, by reading those
    // from the *global* config.
    let tt_csv_output_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(config, "tt_csv_path_pattern")?
            .as_str()
            .ok_or("tt_csv_path_pattern must be a string")?,
    )?;
    let sd_csv_output_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(config, "sd_csv_path_pattern")?
            .as_str()
            .ok_or("sd_csv_path_pattern must be a string")?,
    )?;
    let per_veh_data_csv_output_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(
                config,
                "per_veh_data_csv_path_pattern",
            )?
            .as_str()
            .ok_or("per_veh_data_csv_path_pattern must be a string")?,
    )?;
    let num_veh_on_links_csv_output_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(
                config,
                "num_veh_on_links_csv_path_pattern",
            )?
            .as_str()
            .ok_or("num_veh_on_links_csv_path_pattern must be a string")?,
    )?;
    // this is a stupid way to handle this, since there might be modules that don't need all of these (plotting modules for example), but
    //  because of this function, any experiment set needs to provide all these. But I guess at the same time, the first two can only be
    //  generated together with the other two, so generally, they will either all exist or none of them.
    Ok((
        tt_csv_output_path_pattern,
        sd_csv_output_path_pattern,
        per_veh_data_csv_output_path_pattern,
        num_veh_on_links_csv_output_path_pattern,
    ))
}

/// helper function to get the avg link tt per link enter time and avg link tt csv path patterns
/// from the module's overwrites if existing, otherwise from the *experiment set specific* config.
/// Will replace placeholders {common_output_from_runs_pattern}, {common_extracted_data_pattern},
/// {common_plots_pattern} and {original_dir_to_read_from} in the path patterns, by reading those
/// from the *global* config.
fn get_avg_link_tt_per_le_time_and_avg_tt_csv_path_patterns(
    config: &Config,
    global_config: &GlobalConfig,
    module: &dyn Module,
) -> Result<(String, String), String> {
    // gets the avg_link_tts_over_le_time and avg_link_tts from the expset-configs globals, or
    // from the module's overwrites, if existing.
    // Then, replaces the placeholders {common_output_from_runs_pattern}, {common_extracted_data_pattern},
    // {common_plots_pattern} and {original_dir_to_read_from} in the path patterns, by reading those
    // from the *global* config.
    let avg_link_tts_over_le_time_csv_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(
                config,
                "avg_link_tts_over_le_time_csv_path_pattern",
            )?
            .as_str()
            .ok_or("avg_link_tts_over_le_time_csv_path_pattern must be a string")?,
    )?;
    let avg_link_tts_csv_path_pattern = global_config.replace_common_pattern(
        module
            .get_expset_config_global_parameter_or_overwrite(
                config,
                "avg_link_tts_csv_path_pattern",
            )?
            .as_str()
            .ok_or("avg_link_tts_csv_path_pattern must be a string")?,
    )?;

    Ok((
        avg_link_tts_over_le_time_csv_path_pattern,
        avg_link_tts_csv_path_pattern,
    ))
}

#[typetag::serde]
impl Module for RunRustBasedOnJavaOutput {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "run_experiment_case",
            "./experiments/compare_braess_to_java/runnable_modules/run_rust_based_on_java_output.sh",
            "rust",
        )
    }
    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        Ok(Some(vec![
            get_delete_output_dir_if_existing_extra_str_arg(self.overwrite_mode),
            self.pop_to_use_as_input_pattern.clone(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for RunManyRustItersBasedOnJavaOutput {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "run_many_iters_experiment_case",
            "./experiments/compare_braess_to_java/runnable_modules/run_many_rust_iters_based_on_java_output.sh",
            "rust",
        )
    }
    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let delete_output_dir_if_existing =
            get_delete_output_dir_if_existing_extra_str_arg(self.overwrite_mode);
        Ok(Some(vec![
            delete_output_dir_if_existing,
            self.iterations.to_string(),
            self.pop_to_use_as_input_pattern.clone(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for RunDresdenScenario {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "run_dresden_experiment_case",
            "./experiments/compare_braess_to_java/runnable_modules/run_dresden_scenario.sh",
            "rust",
        )
    }
    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let delete_output_dir_if_existing =
            get_delete_output_dir_if_existing_extra_str_arg(self.overwrite_mode);
        Ok(Some(vec![
            delete_output_dir_if_existing,
            self.iterations.to_string(),
            self.sample_size.to_string(),
            self.num_parts.to_string(),
            self.bin_size.to_string(),
            self.multiply_bin_size_by_one_over_beta.to_string(),
            self.upscale_population_by.to_string(),
        ]))
    }

    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        // this module doesn't use any java seeds, because there is a single input run that is used.
        // So we overwrite the read_from_random_seed_indices variable to contain only one parameter,
        // so that the bash function is only called once per cartesian product of the other parameters
        Some(HashMap::from_iter([(
            "read_from_random_seed_indices".to_string(),
            vec![Value::String("None".to_string())],
        )]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for RunJavaSingleIterBasedOnJavaOutput {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "run_java_single_iter_case",
            "./experiments/compare_braess_to_java/runnable_modules/run_java_single_iter_based_on_java_output.sh",
            "java",
        )
    }

    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        Ok(Some(vec![
            get_delete_output_dir_if_existing_extra_str_arg(self.overwrite_mode),
            self.pop_to_use_as_input_pattern.clone(),
            self.original_output_config_pattern.clone(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for ExtractMeasurementsFromEvents {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "extract_travel_time_sum_dep_case",
            "./experiments/compare_braess_to_java/runnable_modules/extract_tt_and_sd_from_events.sh",
            "rust",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `input_file_stem_pattern` (read from module field)
    /// 2. `input_file_format` (read from module field)
    /// 3. `tt_csv_output_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 4. `sd_csv_output_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 5. `per_veh_data_csv_output_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 6. `num_veh_on_links_csv_output_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 7. `num_parts` (read from module field)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        // these are the csv files to which the measurements will be written.
        // Is read from the expset-configs globals, or from the module's overwrites, if existing.
        let (
            tt_csv_output_path_pattern,
            sd_csv_output_path_pattern,
            per_veh_data_csv_output_path_pattern,
            num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;

        // the input file stem pattern is used to find the input files.
        let input_file_stem_pattern = global_config.replace_common_pattern(
            self.input_file_stem_pattern
                .as_ref()
                .ok_or("input_file_stem_pattern must be set")?,
        )?;

        Ok(Some(vec![
            input_file_stem_pattern,
            self.input_file_format
                .clone()
                .ok_or("input_file_format must be set")?,
            tt_csv_output_path_pattern,
            sd_csv_output_path_pattern,
            per_veh_data_csv_output_path_pattern,
            num_veh_on_links_csv_output_path_pattern,
            self.num_parts.ok_or("num_parts must be set")?.to_string(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for ExtractAvgLinkTravelTimeFromEvents {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "extract_avg_link_travel_time_case",
            "./experiments/compare_braess_to_java/runnable_modules/extract_avg_link_tt_from_events.sh",
            "rust",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `input_file_stem_pattern` (read from module field)
    /// 2. `input_file_format` (read from module field)
    /// 3. `avg_link_tts_over_le_time_csv_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 4. `avg_link_tts_csv_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 5. `num_parts` (read from module field)
    /// 6. `bin_size` (read from module field)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        // these are the csv files to which the measurements will be written.
        // Is read from the expset-configs globals, or from the module's overwrites, if existing.

        let (avg_link_tts_over_le_time_csv_path_pattern, avg_link_tts_csv_path_pattern) =
            get_avg_link_tt_per_le_time_and_avg_tt_csv_path_patterns(config, global_config, self)?;

        // the input file stem pattern is used to find the input files.
        let input_file_stem_pattern = global_config.replace_common_pattern(
            self.input_file_stem_pattern
                .as_ref()
                .ok_or("input_file_stem_pattern must be set")?,
        )?;

        Ok(Some(vec![
            input_file_stem_pattern,
            self.input_file_format
                .clone()
                .ok_or("input_file_format must be set")?,
            avg_link_tts_over_le_time_csv_path_pattern,
            avg_link_tts_csv_path_pattern,
            self.num_parts.ok_or("num_parts must be set")?.to_string(),
            self.bin_size.to_string(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for AddDummyCoordinatesToEvents {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "add_dummy_coordinates_case",
            "./experiments/compare_braess_to_java/runnable_modules/add_dummy_coordinates_to_events.sh",
            "rust",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `input_file_stem_pattern` (read from module field)
    /// 2. `output_file_stem_pattern` (read from module field)
    fn get_extra_str_args(
        &self,
        _config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        // replace common patterns in the input and output file stem patterns, using the global config
        let input_file_stem_pattern = global_config.replace_common_pattern(
            self.input_file_pattern
                .as_ref()
                .ok_or("input_file_stem_pattern must be set")?,
        )?;

        let output_file_stem_pattern = global_config.replace_common_pattern(
            self.output_file_pattern
                .as_ref()
                .ok_or("output_file_stem_pattern must be set")?,
        )?;
        Ok(Some(vec![
            input_file_stem_pattern,
            output_file_stem_pattern,
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PrepareOriginalPopulation {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "prepare_original_population_case",
            "./experiments/compare_braess_to_java/runnable_modules/prepare_original_population.sh",
            "rust",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `skip_if_existing` (read from module field)
    /// 2. `pop_to_be_changed_pattern` (read from module field)
    /// 3. `pop_with_correct_activity_times_pattern` (read from module field)
    /// 4. `vehicle_file_pattern` (read from module field)
    /// 5. `add_access_egress_legs_if_necessary` (read from module field)
    /// 6. `output_file_pattern` (read from module field)
    fn get_extra_str_args(
        &self,
        _config: &Config,
        _global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let skip_if_existing_str = if self.skip_if_existing {
            "true"
        } else {
            "false"
        }
        .to_string();
        let pop_to_be_changed_pattern = self
            .pop_to_be_changed_pattern
            .clone()
            .ok_or("pop_to_be_changed_pattern must be set")?;
        let pop_with_correct_activity_times_pattern = self
            .pop_with_correct_activity_times_pattern
            .clone()
            .unwrap_or("None".to_string());
        let vehicle_file_pattern = self
            .vehicle_file_pattern
            .clone()
            .ok_or("vehicle_file_pattern must be set")?;
        Ok(Some(vec![
            skip_if_existing_str,
            pop_to_be_changed_pattern,
            pop_with_correct_activity_times_pattern,
            vehicle_file_pattern,
            self.add_access_egress_legs_if_necessary.to_string(),
            self.output_file_pattern.clone(),
        ]))
    }

    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        // this module doesn't use any rust seeds, because it only edits the input population.
        // So we overwrite the use_random_seeds variable to contain only one parameter, so that the bash
        // function is only called once per cartesian product of the other parameters
        Some(HashMap::from_iter([(
            "use_random_seeds".to_string(),
            vec![Value::String("None".to_string())],
        )]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdPerSeed {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_per_seed_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_per_seed.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 4. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 5. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 6. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdDiffPerSeed {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_diff_per_seed_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_diff_per_seed.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `secondary_input_tt_csv_path_pattern` (read from module field)
    /// 4. `secondary_input_sd_csv_path_pattern` (read from module field)
    /// 5. `minus_what` (read from module field)
    /// 6. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 7. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 8. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 9. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;

        let secondary_input_tt_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_tt_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_tt_csv_path_pattern must be set")?,
        )?;
        let secondary_input_sd_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_sd_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_sd_csv_path_pattern must be set")?,
        )?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            secondary_input_tt_csv_path_pattern,
            secondary_input_sd_csv_path_pattern,
            self.minus_what.clone(),
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdAvgdOverSeeds {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_avgd_over_seeds_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avgd_over_seeds.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 4. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 5. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 6. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 7. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            seeds_to_use_as_space_sep_str,
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "AvgOverAll", since the plotting function will average over
    ///     all those seeds itself. The seeds that are overwritten are those that are specified in
    ///     the module's `seeds_to_avg_over` field.
    ///     Note: the get_extra_str_args method provides those seeds as a space-separated string to
    ///     the bash function, so that the plotting fct knows which seeds to average over.s
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        Some(
            self.seeds_to_avg_over
                .get_param_sweep_overwrites("AvgOverAll"),
        )
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdAvgdOverSeedsDiff {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_avgd_over_seeds_diff_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avgd_over_seeds_diff.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `secondary_input_tt_csv_path_pattern` (read from module field)
    /// 4. `secondary_input_sd_csv_path_pattern` (read from module field)
    /// 5. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 6. `minus_what` (read from module field)
    /// 7. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 8. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 9. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 10. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;

        let secondary_input_tt_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_tt_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_tt_csv_path_pattern must be set")?,
        )?;
        let secondary_input_sd_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_sd_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_sd_csv_path_pattern must be set")?,
        )?;

        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;

        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            secondary_input_tt_csv_path_pattern,
            secondary_input_sd_csv_path_pattern,
            seeds_to_use_as_space_sep_str,
            self.minus_what.clone(),
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "AvgOverAll", since the plotting function will average over
    ///     all those seeds itself. The seeds that are overwritten are those that are specified in
    ///     the module's `seeds_to_avg_over` field.
    ///     Note: the get_extra_str_args method provides those seeds as a space-separated string to
    ///     the bash function, so that the plotting fct knows which seeds to average over.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        Some(
            self.seeds_to_avg_over
                .get_param_sweep_overwrites("AvgOverAll"),
        )
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdDeviationToNashBoxplotsOverBeta {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_deviation_boxplots_over_beta_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avg_deviations_to_nash_over_beta.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 4. `betas_to_use_as_space_sep_str` (read from expset-config param sweep, and converted to a space-separated string)
    /// 5. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 6. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 7. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 8. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;
        let betas_to_use_as_space_sep_str = get_betas_to_use_as_space_sep_str(config)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            seeds_to_use_as_space_sep_str,
            betas_to_use_as_space_sep_str,
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "UseAll", since the plotting function will use all those
    ///     seeds itself. The seeds that are overwritten are those that are specified in the
    ///     module's `seeds_to_avg_over` field.
    /// 2. The `betas` parameter will be overwritten to contain only the value "UseAll", since
    ///     the plotting function will use all those betas itself.
    /// Motivation: the plotting function will use all betas and seeds_to_avg_over itself, so the
    /// bash function should only be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut overwrites = self.seeds_to_avg_over.get_param_sweep_overwrites("UseAll");
        // each plot contains all betas, so replace the beta array by a single value "UseAll"
        // (it will never be read, but the important part is that it is only one value)
        overwrites.insert(
            "betas".to_string(),
            vec![Value::String("UseAll".to_string())],
        );
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdDeviationToNashScatterplotsOverBeta {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_deviation_scatterplots_over_beta_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avg_deviations_to_nash_over_beta.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 4. `betas_to_use_as_space_sep_str` (read from expset-config param sweep, and converted to a space-separated string)
    /// 5. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 6. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 7. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 8. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;
        let betas_to_use_as_space_sep_str = get_betas_to_use_as_space_sep_str(config)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            seeds_to_use_as_space_sep_str,
            betas_to_use_as_space_sep_str,
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "AvgOverAll", since the plotting function will use all those
    ///     seeds itself. The seeds that are overwritten are those that are specified in the
    ///     module's `seeds_to_avg_over` field.
    /// 2. The `betas` parameter will be overwritten to contain only the value "UseAll", since
    ///     the plotting function will use all those betas itself.
    /// Motivation: the plotting function uses all betas and seeds_to_avg_over itself, so the bash
    /// function should only be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut overwrites = self
            .seeds_to_avg_over
            .get_param_sweep_overwrites("AvgOverAll");
        // each plot contains all betas, so replace the beta array by a single value "UseAll"
        // (it will never be read, but the important part is that it is only one value)
        overwrites.insert(
            "betas".to_string(),
            vec![Value::String("UseAll".to_string())],
        );
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdDeviationToDiffRunBoxplotsOverBeta {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_deviation_boxplots_to_diff_run_over_beta_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avg_deviations_to_diff_run_over_beta.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `secondary_input_tt_csv_path_pattern` (read from module field)
    /// 4. `secondary_input_sd_csv_path_pattern` (read from module field)
    /// 5. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 6. `betas_to_use_as_space_sep_str` (read from expset-config param sweep, and converted to a space-separated string)
    /// 7. `which_deviation` (read from module field)
    /// 8. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 9. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 10. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 11. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        let secondary_input_tt_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_tt_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_tt_csv_path_pattern must be set")?,
        )?;
        let secondary_input_sd_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_sd_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_sd_csv_path_pattern must be set")?,
        )?;
        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;
        let betas_to_use_as_space_sep_str = get_betas_to_use_as_space_sep_str(config)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            secondary_input_tt_csv_path_pattern,
            secondary_input_sd_csv_path_pattern,
            seeds_to_use_as_space_sep_str,
            betas_to_use_as_space_sep_str,
            self.which_deviation.clone(),
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "UseAll", since the plotting function will use all those
    ///     seeds itself. The seeds that are overwritten are those that are specified in the
    ///     module's `seeds_to_avg_over` field.
    /// 2. The `betas` parameter will be overwritten to contain only the value "UseAll", since
    ///     the plotting function will use all those betas itself.
    /// Motivation: the plotting function uses all betas and seeds_to_avg_over itself, so the bash
    /// function should only be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut overwrites = self.seeds_to_avg_over.get_param_sweep_overwrites("UseAll");
        // each plot contains all betas, so replace the beta array by a single value "UseAll"
        // (it will never be read, but the important part is that it is only one value)
        overwrites.insert(
            "betas".to_string(),
            vec![Value::String("UseAll".to_string())],
        );
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotLinkTravelTimeDeviationToSpecificRunBoxplot {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_avg_link_tt_deviation_to_diff_run_boxplot",
            "./experiments/compare_braess_to_java/runnable_modules/plot_avg_link_tt_deviation_to_diff_run_over_beta.sh",
            "python",
        )
    }

    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `secondary_input_tt_csv_path_pattern` (read from module field)
    /// 5. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 6. `betas_to_use_as_space_sep_str` (read from expset-config param sweep, and converted to a space-separated string)
    /// 7. `which_deviation` (read from module field)
    /// 10. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 11. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (_avg_link_tt_per_le_time_path_pattern, avg_link_tt_path_pattern) =
            get_avg_link_tt_per_le_time_and_avg_tt_csv_path_patterns(config, global_config, self)?;
        let secondary_input_tt_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_tt_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_tt_csv_path_pattern must be set")?,
        )?;

        let seeds_to_use_as_space_sep_str =
            SeedsToAvgOver::UseRandomSeeds.get_seeds_to_use_as_str(config)?;

        let betas_to_use_as_space_sep_str = get_betas_to_use_as_space_sep_str(config)?;
        Ok(Some(vec![
            avg_link_tt_path_pattern,
            secondary_input_tt_csv_path_pattern,
            seeds_to_use_as_space_sep_str,
            betas_to_use_as_space_sep_str,
            self.which_deviation.clone(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "UseAll", since the plotting function will use all those
    ///     seeds itself.
    /// 2. The `betas` parameter will be overwritten to contain only the value "UseAll", since
    ///     the plotting function will use all those betas itself.
    /// Motivation: the plotting function uses all betas and seeds_to_avg_over itself, so the bash
    /// function should only be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut overwrites = SeedsToAvgOver::UseRandomSeeds.get_param_sweep_overwrites("UseAll");
        // each plot contains all betas, so replace the beta array by a single value "UseAll"
        // (it will never be read, but the important part is that it is only one value)
        overwrites.insert(
            "betas".to_string(),
            vec![Value::String("UseAll".to_string())],
        );
        overwrites.insert(
            "read_from_random_seed_indices".to_string(),
            vec![Value::String("None".to_string())],
        );
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for PlotTtAndSdDeviationToDiffRunScatterplotsOverBeta {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "plot_deviation_scatterplots_to_diff_run_over_beta_case",
            "./experiments/compare_braess_to_java/runnable_modules/plot_tt_and_sd_avg_deviations_to_diff_run_over_beta.sh",
            "python",
        )
    }
    /// The extra string arguments for this module are:
    /// 1. `tt_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 2. `sd_csv_input_path_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 3. `secondary_input_tt_csv_path_pattern` (read from module field)
    /// 4. `secondary_input_sd_csv_path_pattern` (read from module field)
    /// 5. `seeds_to_use_as_space_sep_str` (read from expset-config param sweep,
    ///     based on the module's `seeds_to_avg_over` field, and converted to a space-separated string)
    /// 6. `betas_to_use_as_space_sep_str` (read from expset-config param sweep, and converted to a space-separated string)
    /// 7. `which_deviation` (read from module field)
    /// 8. `sd_ybotlim` (read from module field `sd_ylims`)
    /// 9. `sd_ytoplim` (read from module field `sd_ylims`)
    /// 10. `tt_ybotlim` (read from module field `tt_ylims`)
    /// 11. `tt_ytoplim` (read from module field `tt_ylims`)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        let secondary_input_tt_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_tt_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_tt_csv_path_pattern must be set")?,
        )?;
        let secondary_input_sd_csv_path_pattern = global_config.replace_common_pattern(
            self.secondary_input_sd_csv_path_pattern
                .as_ref()
                .ok_or("secondary_input_sd_csv_path_pattern must be set")?,
        )?;
        let seeds_to_use_as_space_sep_str =
            self.seeds_to_avg_over.get_seeds_to_use_as_str(config)?;
        let betas_to_use_as_space_sep_str = get_betas_to_use_as_space_sep_str(config)?;
        Ok(Some(vec![
            tt_csv_input_path_pattern,
            sd_csv_input_path_pattern,
            secondary_input_tt_csv_path_pattern,
            secondary_input_sd_csv_path_pattern,
            seeds_to_use_as_space_sep_str,
            betas_to_use_as_space_sep_str,
            self.which_deviation.clone(),
            self.sd_ylims[0].to_string(),
            self.sd_ylims[1].to_string(),
            self.tt_ylims[0].to_string(),
            self.tt_ylims[1].to_string(),
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. Either `use_random_seeds` or `read_from_random_seed_indices` will be overwritten to
    ///     contain only the value "AvgOverAll", since the plotting function will use all those
    ///     seeds itself. The seeds that are overwritten are those that are specified in the
    ///     module's `seeds_to_avg_over` field.
    /// 2. The `betas` parameter will be overwritten to contain only the value "UseAll", since
    ///     the plotting function will use all those betas itself.
    /// Motivation: the plotting function uses all betas and seeds_to_avg_over itself, so the bash
    /// function should only be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let mut overwrites = self
            .seeds_to_avg_over
            .get_param_sweep_overwrites("AvgOverAll");
        // each plot contains all betas, so replace the beta array by a single value "UseAll"
        // (it will never be read, but the important part is that it is only one value)
        overwrites.insert(
            "betas".to_string(),
            vec![Value::String("UseAll".to_string())],
        );
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[typetag::serde]
impl Module for ReformatOriginalExtractedMeasurements {
    fn get_bash_function(&self) -> BashFunction {
        BashFunction::new(
            "reformat_original_java_extracted_measurements_case",
            "./experiments/compare_braess_to_java/runnable_modules/reformat_original_measurements.sh",
            "rust",
        )
    }
    /// The extra string arguments for this module are:
    /// 1. `original_tt_tsv_file_pattern` (read from module field)
    /// 2. `original_sd_tsv_file_pattern` (read from module field)
    /// 3. `reformatted_tt_csv_file_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    /// 4. `reformatted_sd_csv_file_pattern` (read from expset-configs globals, or from the module's overwrites, if existing)
    fn get_extra_str_args(
        &self,
        config: &Config,
        global_config: &GlobalConfig,
    ) -> Result<Option<Vec<String>>, String> {
        let (
            reformatted_tt_csv_file_pattern,
            reformatted_sd_csv_file_pattern,
            _per_veh_data_csv_input_path_pattern,
            _num_veh_on_links_csv_output_path_pattern,
        ) = get_tt_and_sd_csv_path_patterns(config, global_config, self)?;
        // replace placeholders in file name
        let original_tt_tsv_file_pattern = global_config.replace_common_pattern(
            self.original_tt_tsv_file_pattern
                .as_ref()
                .ok_or("original_tt_tsv_file_pattern must be set")?,
        )?;
        let original_sd_tsv_file_pattern = global_config.replace_common_pattern(
            self.original_sd_tsv_file_pattern
                .as_ref()
                .ok_or("original_sd_tsv_file_pattern must be set")?,
        )?;
        Ok(Some(vec![
            original_tt_tsv_file_pattern,
            original_sd_tsv_file_pattern,
            reformatted_tt_csv_file_pattern,
            reformatted_sd_csv_file_pattern,
        ]))
    }

    /// The param sweep overwrites for this module are:
    /// 1. The `use_random_seeds` parameter will be overwritten to contain only the value "None",
    ///     since this module doesn't use any use_random seeds, and the bash function should only
    ///    be called once per cartesian product of the other parameters.
    fn get_param_sweep_overwrites(&self) -> Option<HashMap<String, Vec<Value>>> {
        let overwrites = HashMap::from_iter([(
            "use_random_seeds".to_string(),
            vec![Value::String("None".to_string())],
        )]);
        Some(overwrites)
    }

    fn get_expset_config_overwrites(&self) -> Option<HashMap<String, Value>> {
        self.overwrites.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    // TODO think about if I need a test here, for e.g. making sure that nothing panics or smth.
    //  Also at some point consider to make things more solid, like verifying that the config file
    //  is valid, and that the modules are valid, etc.

    #[test]
    fn test_config_reading() {
        // Test the config reading functionality

        let parsed_config: Config = serde_yaml::from_reader(
            File::open("./../experiments/compare_braess_to_java/experiment_sets/test_config.yaml")
                .expect("Failed to open test config file"),
        )
        .expect("Failed to parse test config file");
        assert_eq!(
            parsed_config
                .module_parameter_combination_count(
                    "replace_activity_times_and_add_access_egress_legs_in_population"
                )
                .expect("Failed to count prepare-module combinations"),
            3
        );
        assert_eq!(
            parsed_config
                .module_parameter_combination_count("run_rust_based_on_java_output")
                .expect("Failed to count simulation-module combinations"),
            6
        );
        assert_eq!(
            parsed_config
                .module_parameter_combination_count("plot_tt_and_sd_avgd_over_seeds")
                .expect("Failed to count plot-module combinations"),
            3
        );

        let expected_config = Config {
            globals: Some(HashMap::from([
                (
                    "experiment_set_name".to_string(),
                    Value::String("test_set".to_string()),
                ),
                (
                    "base_output_dir".to_string(),
                    Value::String("/tmp/output".to_string()),
                ),
                ("max_parallel_jobs".to_string(), Value::Number(8.into())),
            ])),
            param_sweep: HashMap::from([
                ("betas".to_string(), vec![Value::Number(1.into())]),
                (
                    "read_from_random_seed_indices".to_string(),
                    vec![
                        Value::Number(1.into()),
                        Value::Number(20.into()),
                        Value::Number(4.into()),
                    ],
                ),
                (
                    "use_random_seeds".to_string(),
                    vec![Value::Number(42.into()), Value::Number(43.into())],
                ),
            ]),
            modules: vec![
                ModuleConfigEntry::new(
                    "replace_activity_times_and_add_access_egress_legs_in_population".to_string(),
                    Box::new(PrepareOriginalPopulation {
                        pop_to_be_changed_pattern: None,
                        pop_with_correct_activity_times_pattern: None,
                        vehicle_file_pattern: None,
                        output_file_pattern: "somePattern".to_string(),
                        add_access_egress_legs_if_necessary: false,
                        skip_if_existing: false,
                        overwrites: Some(HashMap::from_iter([(
                            "max_parallel_jobs".to_string(),
                            Value::String("1".to_string()),
                        )])),
                    }),
                ),
                ModuleConfigEntry::new(
                    "run_rust_based_on_java_output".to_string(),
                    Box::new(RunRustBasedOnJavaOutput {
                        overwrite_mode: OverwriteFiles::DeleteDirectoryIfExists,
                        pop_to_use_as_input_pattern: "SomePattern".to_string(),
                        overwrites: None,
                    }),
                ),
                ModuleConfigEntry::new(
                    "plot_tt_and_sd_avgd_over_seeds".to_string(),
                    Box::new(PlotTtAndSdAvgdOverSeeds {
                        overwrites: None,
                        seeds_to_avg_over: SeedsToAvgOver::UseRandomSeeds,
                        sd_ylims: [0.0, 1.0],
                        tt_ylims: [0.0, 1.0],
                    }),
                ),
            ],
        };
        assert_eq!(
            parsed_config.globals, expected_config.globals,
            "Parsed config globals do not match expected config globals"
        );
        assert_eq!(
            parsed_config.param_sweep, expected_config.param_sweep,
            "Parsed config param_sweep does not match expected config param_sweep"
        );
        assert_eq!(
            parsed_config.modules.len(),
            expected_config.modules.len(),
            "Parsed config modules length does not match expected config modules length"
        );
        for (parsed_module, expected_module) in parsed_config
            .modules
            .iter()
            .zip(expected_config.modules.iter())
        {
            assert_eq!(
                parsed_module.module_id, expected_module.module_id,
                "Parsed module name does not match expected module name"
            );
        }
    }
}
