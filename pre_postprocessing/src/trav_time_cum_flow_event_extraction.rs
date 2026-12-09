#![allow(ambiguous_glob_imports)]
use matsim_rust::simulation::events::{
    EventHandlerRegisterFn, EventsManager, LinkEnterEvent, LinkLeaveEvent,
    VehicleEntersTrafficEvent, VehicleLeavesTrafficEvent,
};
use matsim_rust::simulation::id::Id;
use matsim_rust::simulation::scenario::network::Link;
use matsim_rust::simulation::scenario::vehicles::InternalVehicle;
use matsim_rust::simulation::time::SimTime;
use nohash_hasher::IntMap;
use polars::df;
use polars::prelude::*;
// this function is technically automatically imported in the prelude above, but it is ambiguous,
// which throws warnings or errors depending on the rust version.
// Unclear if it is even fixed in the newest polars version.as
// So we import the one we want explicitly here, with a custom name.
use polars_lazy::prelude::sum_horizontal as polars_lazy_sum_horizontal;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::fs::{File, create_dir_all};
use std::ops::{Div, Sub};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tracing::info;

/// The status of a vehicle that has been encountered in the events, either because it entered
/// traffic, because it entered a link that indicates a certain path or because it left traffic.
/// This is used and updated by the `TravelTimePerPathCSVWriter` event handler when processing
/// events, with the first two variants as a sort of cache, and the last state later being used
/// to extract the travel times.
enum VehicleStatus {
    HasDeparted(SimTime),                 // departure time
    IsOnPath(usize, SimTime),             // path index, departure time
    HasArrived(usize, SimTime, Duration), // path index, departure time, travel time
}

enum TimeStatus {
    HasEntered(SimTime), // entry time
    HasExited(Duration), // travel time
}
#[derive(Debug)]
pub struct UnimplementedNamedMapError(String);

impl Display for UnimplementedNamedMapError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Error for UnimplementedNamedMapError {}

pub struct LinkToPathMap(IntMap<Id<Link>, usize>);

impl LinkToPathMap {
    pub fn named(name: &str) -> Result<Self, UnimplementedNamedMapError> {
        match name.to_lowercase().as_str() {
            "braess" => Ok(LinkToPathMap(IntMap::from_iter([
                (Id::create("3_5"), 0),
                (Id::create("3_4"), 1),
                (Id::create("2_4"), 2),
            ]))),
            _ => Err(UnimplementedNamedMapError(format!(
                "No link to path map with name {} implemented",
                name,
            ))),
        }
    }
}

/// A set of links on which to measure travel time. Each link comes with a set of indices of paths that include that link
pub struct LinksToMeasureTimeOnSet(BTreeSet<(Id<Link>, BTreeSet<u32>)>);

impl LinksToMeasureTimeOnSet {
    pub fn named(name: &str) -> Result<Self, UnimplementedNamedMapError> {
        match name.to_lowercase().as_str() {
            "braess" => Ok(LinksToMeasureTimeOnSet(BTreeSet::from_iter([
                (Id::create("1_2"), BTreeSet::from_iter([0, 1, 2])),
                (Id::create("2_3"), BTreeSet::from_iter([0, 1])),
                (Id::create("2_4"), BTreeSet::from_iter([2])),
                (Id::create("3_4"), BTreeSet::from_iter([1])),
                (Id::create("3_5"), BTreeSet::from_iter([0])),
                (Id::create("4_5"), BTreeSet::from_iter([1, 2])),
            ]))),
            _ => Err(UnimplementedNamedMapError(format!(
                "No links to measure time between set with name {} implemented",
                name,
            ))),
        }
    }
}

/// An events handler that writes travel times, grouped by path taken, and averaged across all
/// vehicles with the same departure time,into a csv file.
/// Expected use case is scenarios where paths can be uniquely determined by a single link and every
/// vehicle is only used once.
pub struct TravelTimeAndSumDepPerPathCSVWriter {
    /// data about departure time, travel time and path are stored here once found in the events
    vehicle_data_cache: IntMap<Id<InternalVehicle>, VehicleStatus>,
    time_data_per_vehicle_cache: IntMap<Id<InternalVehicle>, IntMap<Id<Link>, TimeStatus>>,
    /// map from link ids to an integer representing a path
    link_to_path_lookup: LinkToPathMap, // = IntMap<Id<Link>, usize>
    /// set of links on which to measure the time. Every link comes with a set of path indices on
    /// on which the link is contained.
    links_to_measure_time_on_set: LinksToMeasureTimeOnSet, // = BTreeet<(Id<Link>, BTreeSet<u32>)>
    /// path to the csv file into which travel times are written
    tt_output_csv_path: PathBuf,
    /// path to the csv file into which summed departures are written
    sd_output_csv_path: PathBuf,
    /// path to the per-vehicle csv file into which their travel times and path data is written
    per_veh_data_csv_path: PathBuf,
    /// path to the csv file into which the number of vehicles on measured links over time is written
    num_veh_on_links_csv_path: PathBuf,
    /// per link and timestamp, records +1 (enter) and -1 (leave) deltas for active vehicle counts
    link_count_deltas: IntMap<Id<Link>, BTreeMap<SimTime, i32>>,
    /// parameter `beta` that was used when simulating the scenario; this is used to scale the
    /// summed departures value (we want it to be given in PCU's/PCE's)
    beta: usize,
}

impl TravelTimeAndSumDepPerPathCSVWriter {
    pub fn new(
        link_to_path_map: LinkToPathMap,
        links_to_measure_time_on_list: LinksToMeasureTimeOnSet,
        tt_csv_path: impl AsRef<Path>,
        sd_csv_path: impl AsRef<Path>,
        per_veh_data_csv_path: impl AsRef<Path>,
        num_veh_on_links_csv_path: impl AsRef<Path>,
        beta: usize,
    ) -> Self {
        Self {
            vehicle_data_cache: IntMap::default(),
            time_data_per_vehicle_cache: IntMap::default(),
            link_to_path_lookup: link_to_path_map,
            links_to_measure_time_on_set: links_to_measure_time_on_list,
            tt_output_csv_path: tt_csv_path.as_ref().to_owned(),
            sd_output_csv_path: sd_csv_path.as_ref().to_owned(),
            per_veh_data_csv_path: per_veh_data_csv_path.as_ref().to_owned(),
            num_veh_on_links_csv_path: num_veh_on_links_csv_path.as_ref().to_owned(),
            link_count_deltas: IntMap::default(),
            beta,
        }
    }

    fn update_link_count_delta(&mut self, link: &Id<Link>, time: SimTime, delta: i32) {
        let deltas_for_link = self
            .link_count_deltas
            .entry(link.clone())
            .or_insert_with(BTreeMap::new);
        let entry = deltas_for_link.entry(time).or_insert(0);
        *entry += delta;
    }

    /// when processing vehicle enters traffic event, store that the vehicle has departed
    pub fn on_vet(&mut self, e: &VehicleEntersTrafficEvent) {
        match self.vehicle_data_cache.entry(e.vehicle.clone()) {
            // if the vehicle is already in the map, something is wrong, panic correspondingly.
            Entry::Occupied(data) => match data.get() {
                VehicleStatus::HasDeparted(dep_time) => {
                    panic!(
                        "Vehicle {} entered traffic again after already doing so at time {}",
                        e.vehicle, dep_time
                    )
                }
                VehicleStatus::IsOnPath(path, dep_time) => {
                    panic!(
                        "Vehicle {} entered traffic again while already on path {}, having entered \
                        traffic at time {}",
                        e.vehicle, path, dep_time
                    )
                }
                VehicleStatus::HasArrived(_path, dep_time, travel_time) => {
                    panic!(
                        "Vehicle {} entered traffic again after leaving at time {}, and having \
                        arrived after a duration of {:?}. Panicking, since otherwise the first \
                        trip would not be recorded.",
                        e.vehicle, dep_time, travel_time
                    )
                }
            },
            // if the vehicle is not yet in the map, all good
            Entry::Vacant(_data) => {}
        }
        self.vehicle_data_cache
            .insert(e.vehicle.clone(), VehicleStatus::HasDeparted(e.time));
    }

    /// when processing vehicle leaves traffic events, verify that the vehicle has entered traffic
    /// and has a path assigned, and then store that it has arrived, with the travel time
    pub fn on_vlt(&mut self, e: &VehicleLeavesTrafficEvent) {
        match self.vehicle_data_cache.entry(e.vehicle.clone()) {
            Entry::Occupied(mut entry) => match entry.get() {
                VehicleStatus::HasDeparted(dep_time) => {
                    panic!(
                        "Vehicle {} entered traffic at time {}, but left traffic before its path was determined",
                        e.vehicle, dep_time
                    )
                }
                // expected current status: vehicle is on some path
                VehicleStatus::IsOnPath(path, dep_time) => {
                    entry.insert(VehicleStatus::HasArrived(
                        *path,
                        *dep_time,
                        e.time.saturating_sub(dep_time.as_duration()).as_duration(),
                    ));
                }
                VehicleStatus::HasArrived(_path, dep_time, travel_time) => {
                    panic!(
                        "Vehicle {} arrived again after already arriving at time {}",
                        e.vehicle,
                        dep_time.saturating_add(*travel_time)
                    );
                }
            },
            Entry::Vacant(_entry) => {
                panic!("Vehicle {} left traffic without entering first", e.vehicle)
            }
        }
    }

    /// when processing link enter events, check if the link is an indicator for a path, if yes,
    /// update the vehicle status to being on that path.
    pub fn on_entered_link(&mut self, e: &LinkEnterEvent) {
        // check if the entered link is one that is mapped to a path index
        // (e.g. center, top, bottom in Braess)
        if let Some(index) = self.link_to_path_lookup.0.get(&e.link.clone()) {
            match self.vehicle_data_cache.entry(e.vehicle.clone()) {
                Entry::Occupied(mut veh_entry) => match veh_entry.get() {
                    // update the vehicle status to IsOnPath with the path index
                    VehicleStatus::HasDeparted(dep_time) => {
                        veh_entry.insert(VehicleStatus::IsOnPath(*index, *dep_time));
                    }
                    VehicleStatus::IsOnPath(path, _dep_time) => {
                        // if vehicle is already on a path, check if the path index matches the one for the entered link
                        if path != index {
                            panic!(
                                "Vehicle {} entered link {} which is mapped to path {}, while already on path {}",
                                e.vehicle, e.link, index, path
                            )
                        }
                    }
                    VehicleStatus::HasArrived(_path, dep_time, travel_time) => {
                        panic!(
                            "Vehicle {} entered link {} after already arriving at time {}",
                            e.vehicle,
                            e.link,
                            dep_time.saturating_add(*travel_time)
                        )
                    }
                },
                Entry::Vacant(_veh_entry) => {
                    panic!(
                        "Vehicle {} entered link {} without entering traffic first",
                        e.vehicle, e.link
                    )
                }
            }
        }
        // check if the entered link is one of the links on which we want to measure travel time
        if self
            .links_to_measure_time_on_set
            .0
            .iter()
            .any(|(link, _set_of_path_indices)| link == &e.link)
        {
            self.update_link_count_delta(&e.link, e.time, 1);
            // if yes, go into time cache for this vehicle...
            match self.time_data_per_vehicle_cache.entry(e.vehicle.clone()) {
                // if the vehicle is already in the time cache, check if it has already entered this link
                Entry::Occupied(mut time_cache_per_link_for_vehicle) => {
                    // Check if the vehicle has already entered this link
                    match time_cache_per_link_for_vehicle
                        .get_mut()
                        .entry(e.link.clone())
                    {
                        // if yes, panic
                        Entry::Occupied(_time_entry) => {
                            panic!(
                                "Vehicle {} entered link {} again without leaving first, which is unexpected",
                                e.vehicle, e.link
                            )
                        }
                        // if the vehicle has not yet entered this link, insert the entry time
                        Entry::Vacant(time_status_of_veh_on_this_link_entry) => {
                            time_status_of_veh_on_this_link_entry
                                .insert(TimeStatus::HasEntered(e.time));
                        }
                    }
                }
                // if the vehicle is not yet in the time cache, insert it with the entry time for this link
                Entry::Vacant(vehicle_entry) => {
                    vehicle_entry.insert(IntMap::from_iter([(
                        e.link.clone(),
                        TimeStatus::HasEntered(e.time),
                    )]));
                }
            }
            // match self.time_data_per_vehicle_cache.entry(e.vehicle.clone()) {
            //     Entry::Occupied(mut time_entry) => match time_entry.get() {
            //         TimeStatus::HasEntered(entry_time) => {
            //             panic!(
            //                 "Vehicle {} entered link {} again after already entering at time {} without exiting first, which is unexpected",
            //                 e.vehicle, e.link, entry_time
            //             )
            //         }
            //         TimeStatus::HasExited(_travel_time) => {
            //             panic!(
            //                 "Vehicle {} entered link {} again after already exiting, which is unexpected (This is not illegal in MATSim but should not happen here.)",
            //                 e.vehicle, e.link
            //             )
            //         }
            //     },
            //     Entry::Vacant(mut time_entry) => {
            //         time_entry.insert(TimeStatus::HasEntered(e.time));
            //     }
            // }
        }
    }

    pub fn on_left_link(&mut self, e: &LinkLeaveEvent) {
        if self
            .links_to_measure_time_on_set
            .0
            .iter()
            .any(|(link, _set_of_path_indices)| link == &e.link)
        {
            self.update_link_count_delta(&e.link, e.time, -1);
            match self.time_data_per_vehicle_cache.entry(e.vehicle.clone()) {
                Entry::Occupied(mut time_cache_per_link_for_vehicle) => {
                    match time_cache_per_link_for_vehicle
                        .get_mut()
                        .entry(e.link.clone())
                    {
                        Entry::Occupied(mut time_entry) => match time_entry.get() {
                            TimeStatus::HasEntered(entry_time) => {
                                let travel_time = e
                                    .time
                                    .saturating_sub(entry_time.as_duration())
                                    .as_duration();
                                info!(
                                    "Vehicle {} left link {} after entering at time {}, travel time: {:?}",
                                    e.vehicle, e.link, entry_time, travel_time
                                );
                                time_entry.insert(TimeStatus::HasExited(travel_time));
                            }
                            TimeStatus::HasExited(_travel_time) => {
                                panic!(
                                    "Vehicle {} left link {} again after already exiting, which is unexpected.",
                                    e.vehicle, e.link
                                )
                            }
                        },
                        Entry::Vacant(_time_entry) => {
                            panic!(
                                "Vehicle {} left link {} without entering first, which is unexpected",
                                e.vehicle, e.link
                            )
                        }
                    }
                }
                Entry::Vacant(_time_cache_per_link_for_vehicle) => {
                    panic!(
                        "Vehicle {} has no time data per link cache but is leaving link {} on which travel time is to be measured.",
                        e.vehicle, e.link
                    )
                }
            }
            // match self.time_data_per_vehicle_cache.entry(e.vehicle.clone()) {
            //     Entry::Occupied(mut time_entry) => match time_entry.get() {
            //         TimeStatus::HasEntered(entry_time) => {
            //             let travel_time = e
            //                 .time
            //                 .saturating_sub(entry_time.as_duration())
            //                 .as_duration();
            //             info!(
            //                 "Vehicle {} left link {} after entering at time {}, travel time: {:?}",
            //                 e.vehicle, e.link, entry_time, travel_time
            //             );
            //             time_entry.insert(TimeStatus::HasExited(travel_time));
            //         }
            //         TimeStatus::HasExited(_travel_time) => {
            //             panic!(
            //                 "Vehicle {} left link {} again after already exiting, which is unexpected (This is not illegal in MATSim but should not happen here.)",
            //                 e.vehicle, e.link
            //             )
            //         }
            //     },
            //     Entry::Vacant(_time_entry) => {
            //         panic!(
            //             "Vehicle {} left link {} without entering first, which is unexpected",
            //             e.vehicle, e.link
            //         )
            //     }
            // }
        }
    }

    pub fn on_finish(&mut self) {
        let successful_vehicle_data = self
            .vehicle_data_cache
            .iter()
            .filter(|(vehicle, status)| match status {
                VehicleStatus::HasDeparted(time) => {
                    info!(
                        "Vehicle {} departed at time {} but did not arrive at any named path. \
                        Ignored in travel time extraction.",
                        vehicle, time
                    );
                    false
                }
                VehicleStatus::IsOnPath(path, time) => {
                    info!(
                        "Vehicle {} departed at time {} and entered path {} but did not arrive. \
                        Ignored in travel time extraction.",
                        vehicle, time, path
                    );
                    false
                }
                VehicleStatus::HasArrived(_, _, _) => true,
            })
            .collect::<IntMap<&Id<InternalVehicle>, &VehicleStatus>>();

        let successful_time_on_link_data = self
            .time_data_per_vehicle_cache
            .iter()
            .filter(|(vehicle, time_data)| {
                if !successful_vehicle_data.contains_key(vehicle) {
                    info!(
                        "Vehicle {} has time data for links but did not arrive at any named path. \
                        Ignored in all travel time extraction.",
                        vehicle
                    );
                    return false;
                }
                let all_entered_links_exited = self.links_to_measure_time_on_set.0.iter().all(
                    |(link, _set_of_path_indices)| {
                        match time_data.get(link) {
                            Some(TimeStatus::HasExited(_travel_time)) => true,
                            Some(TimeStatus::HasEntered(entry_time)) => {
                                info!(
                                    "Vehicle {} entered link {} at time {} but did not exit. \
                                Ignored in all travel time extraction.",
                                    vehicle, link, entry_time
                                );
                                false
                            }
                            None => true, // it is normal behavior if a vehicle did not enter a link
                        }
                    },
                );
                all_entered_links_exited
            })
            .collect::<IntMap<&Id<InternalVehicle>, &IntMap<Id<Link>, TimeStatus>>>();

        let earliest_departure_time = successful_vehicle_data
            .values()
            .map(|status| match status {
                VehicleStatus::HasArrived(_path, departure_time, _travel_time) => departure_time,
                _ => panic!("Unexpected vehicle status, only arrived vehicles expected"),
            })
            .min()
            .expect("No successful vehicle data found");

        // TODO I think this is unsafe because the order of the keys and values is not guaranteed to be the same always
        let mut veh_df: DataFrame = df!(
            "vehicle_id" => successful_vehicle_data
                .keys()
                .map(|id| id.to_string())
                .collect::<Vec<_>>(),
            "departure_time" => successful_vehicle_data
                .values()
                .map(|status| match status {
                    VehicleStatus::HasArrived(_path, departure_time, _travel_time) => {
                        departure_time
                        // subtract the earliest departure time, so that the first departure time is 0.0 (the time before is just the access/egress legs)
                        .sub(*earliest_departure_time)
                        .as_duration().as_secs_f64()
                    },
                    _ => panic!("Unexpected vehicle status, only arrived vehicles expected"),
                })
                .collect::<Vec<_>>(),
            "travel_time" => successful_vehicle_data
                .values()
                .map(|status| match status {
                    VehicleStatus::HasArrived(_path, _departure_time, travel_time) => {
                        travel_time.as_secs_f64()
                    },
                    _ => panic!("Unexpected vehicle status, only arrived vehicles expected"),
                })
                .collect::<Vec<_>>(),
            "path_index" => successful_vehicle_data
                .values()
                .map(|status| match status {
                    VehicleStatus::HasArrived(path, _departure_time, _travel_time) => {
                        *path as u32
                    },
                    _ => panic!("Unexpected vehicle status, only arrived vehicles expected"),
                })
                .collect::<Vec<_>>(),
        )
        .expect("Failed to create vehicle DataFrame");

        // for every link that we are tracking travel time on, add a column to the vehicle DataFrame with the travel time on that link
        for (link, _set_of_path_indices) in self.links_to_measure_time_on_set.0.iter() {
            let link_tt_col = veh_df
                .column("vehicle_id")
                .expect("Failed to get vehicle_id column")
                .str()
                .expect("vehicle_id column is not utf8")
                .into_no_null_iter()
                .map(|veh_id| {
                    let vehicle_id = Id::<InternalVehicle>::get_from_ext(veh_id);
                    let time_data = successful_time_on_link_data.get(&vehicle_id).unwrap_or_else(|| {
                        panic!(
                            "Vehicle {} is missing from successful_time_on_link_data",
                            veh_id
                        )
                    });

                    match time_data.get(link) {
                        Some(TimeStatus::HasExited(travel_time)) => travel_time.as_secs_f64(),
                        Some(TimeStatus::HasEntered(entry_time)) => {
                            panic!(
                                "Vehicle {} entered link {} at time {} but did not exit, which should have been filtered out earlier",
                                veh_id, link, entry_time
                            )
                        }
                        None => f64::NAN,
                    }
                })
                .collect::<Vec<_>>();

            veh_df
                .with_column(Column::new(
                    format!("travel_time_on_link_{}", link).into(),
                    link_tt_col,
                ))
                .expect("Failed to add travel time on link column to vehicle DataFrame");
        }

        let unique_path_indices = {
            // get all path indices
            let mut path_indices: Vec<_> = self.link_to_path_lookup.0.values().copied().collect();
            // sort and then remove duplicates
            path_indices.sort_unstable();
            path_indices.dedup();
            path_indices
        };

        // define how to aggregate the data for all vehicles with the same departure time
        let aggs =
            unique_path_indices // go through all path indices
                .iter()
                .copied()
                .map(|path_index| {
                    // for each path index, aggregate mean travel times
                    col("travel_time")
                        .filter(col("path_index").eq(lit(path_index as u32)))
                        .mean()
                        .alias(format!("avg_travel_time_path_{}", path_index))
                })
                // then also aggregate the mean travel time for all vehicles, regardless of path
                .chain(std::iter::once(
                    col("travel_time").mean().alias("avg_travel_time"),
                ))
                .chain(self.links_to_measure_time_on_set.0.iter().map(
                    |(link, set_of_path_indices)| {
                        // first, assume that for every row in the dataframe, the path index is not in the set of path indices for this link
                        let mut path_index_is_in_set = lit(false);
                        // then go through the set of path indices for this link
                        for path_index in set_of_path_indices {
                            // update each row with "or" logic
                            path_index_is_in_set =
                                path_index_is_in_set.or(col("path_index").eq(lit(*path_index)));
                        }
                        // now, filter the travel time on this link by the path index being in the set
                        col(format!("travel_time_on_link_{}", link))
                            .filter(path_index_is_in_set)
                            .mean()
                            .alias(format!("avg_travel_time_on_link_{}", link))
                    },
                ))
                .collect::<Vec<_>>();

        let tt_df = veh_df
            .clone()
            .lazy()
            .group_by([col("departure_time")])
            .agg(aggs)
            .sort(["departure_time"], SortMultipleOptions::default());

        let sd_df = veh_df
            .clone()
            .lazy()
            // call departure time "time" here, since what we want to report is the amount of
            // vehicles that have departed up to that time
            .group_by([col("departure_time").alias("time")])
            .agg(
                unique_path_indices
                    .iter()
                    .copied()
                    .map(|path_index| {
                        col("path_index")
                            .filter(col("path_index").eq(lit(path_index as u32)))
                            .count()
                            .alias(format!("sum_departures_path_{}", path_index))
                    })
                    .collect::<Vec<_>>(),
            )
            .sort(["time"], SortMultipleOptions::default())
            .with_columns(
                unique_path_indices
                    .iter()
                    .copied()
                    .map(|path_index| {
                        col(format!("sum_departures_path_{}", path_index))
                            .cum_sum(false)
                            // divide entire column by beta^2 to get the sum of departures in PCU's/PCE's
                            .div(lit(self.beta.pow(2) as f64))
                            .alias(format!("sum_departures_path_{}", path_index))
                    })
                    .collect::<Vec<_>>(),
            )
            .with_columns([polars_lazy_sum_horizontal(
                unique_path_indices
                    .iter()
                    .copied()
                    .map(|path_index| col(format!("sum_departures_path_{}", path_index)))
                    .collect::<Vec<_>>(),
                true,
            )
            .unwrap()
            .alias("sum_departures_total")]);

        let all_times = self
            .link_count_deltas
            .values()
            .flat_map(|deltas| deltas.keys().copied())
            .collect::<BTreeSet<_>>();
        let all_times_vec = all_times.into_iter().collect::<Vec<_>>();

        let mut num_veh_on_links_df = df!(
            "time" => all_times_vec
                .iter()
                .map(|time| time.as_duration().as_secs_f64())
                .collect::<Vec<_>>(),
        )
        .expect("Failed to create base num_vehicles_on_links DataFrame");

        for (link, _set_of_path_indices) in &self.links_to_measure_time_on_set.0 {
            let deltas = self
                .link_count_deltas
                .get(link)
                .cloned()
                .unwrap_or_else(BTreeMap::new);
            let mut running_count = 0i64;
            let counts = all_times_vec
                .iter()
                .map(|time| {
                    if let Some(delta) = deltas.get(time) {
                        running_count += *delta as i64;
                    }
                    running_count
                })
                .collect::<Vec<_>>();

            num_veh_on_links_df
                .with_column(Column::new(
                    format!("num_vehicles_on_link_{}", link).into(),
                    counts,
                ))
                .expect("Failed to add num vehicles on link column");
        }

        create_dir_all(
            self.tt_output_csv_path
                .parent()
                .expect("Failed to get parent directory of output csv path"),
        )
        .expect("Failed to create tt csv output directory");

        let mut file =
            File::create(&self.tt_output_csv_path).expect("Failed to create tt csv file");
        CsvWriter::new(&mut file)
            .finish(&mut tt_df.collect().expect("Failed to collect result"))
            .expect("Failed to write tt csv file");

        create_dir_all(
            self.sd_output_csv_path
                .parent()
                .expect("Failed to get parent directory of output csv path"),
        )
        .expect("Failed to create sd csv output directory");

        let mut file =
            File::create(&self.sd_output_csv_path).expect("Failed to create sd csv file");
        CsvWriter::new(&mut file)
            .finish(
                &mut sd_df
                    .sort(["time"], SortMultipleOptions::default())
                    .collect()
                    .expect("Failed to collect result"),
            )
            .expect("Failed to write sd csv file");

        create_dir_all(
            self.per_veh_data_csv_path
                .parent()
                .expect("Failed to get parent directory of per vehicle data csv path"),
        )
        .expect("Failed to create per vehicle data csv output directory");

        let mut file = File::create(&self.per_veh_data_csv_path)
            .expect("Failed to create per vehicle data csv file");
        CsvWriter::new(&mut file)
            .finish(
                &mut veh_df
                    // better to sort by departure time than vehicle id, since the latter is a string
                    .sort(["departure_time"], SortMultipleOptions::default())
                    .expect("Failed to sort vehicle DataFrame by departure time"),
            )
            .expect("Failed to write per vehicle data csv file");

        create_dir_all(
            self.num_veh_on_links_csv_path
                .parent()
                .expect("Failed to get parent directory of num vehicles on links csv path"),
        )
        .expect("Failed to create num vehicles on links csv output directory");

        let mut file = File::create(&self.num_veh_on_links_csv_path)
            .expect("Failed to create num vehicles on links csv file");
        CsvWriter::new(&mut file)
            .finish(
                &mut num_veh_on_links_df
                    .sort(["time"], SortMultipleOptions::default())
                    .expect("Failed to sort num_vehicles_on_links DataFrame by time"),
            )
            .expect("Failed to write num vehicles on links csv file");
    }

    pub fn register_fn(
        link_to_path_map: LinkToPathMap,
        links_to_measure_time_on_list: LinksToMeasureTimeOnSet,
        tt_csv_path: impl AsRef<Path> + Send + 'static,
        sd_csv_path: impl AsRef<Path> + Send + 'static,
        per_veh_data_csv_path: impl AsRef<Path> + Send + 'static,
        num_veh_on_links_csv_path: impl AsRef<Path> + Send + 'static,
        beta: usize,
    ) -> Box<EventHandlerRegisterFn> {
        // register the function to extract event times from the simulation
        Box::new(move |events_mgr: &mut EventsManager| {
            let event_time_extractor =
                Rc::new(RefCell::new(TravelTimeAndSumDepPerPathCSVWriter::new(
                    link_to_path_map,
                    links_to_measure_time_on_list,
                    tt_csv_path,
                    sd_csv_path,
                    per_veh_data_csv_path,
                    num_veh_on_links_csv_path,
                    beta,
                )));
            let event_time_extractor_1 = event_time_extractor.clone();
            let event_time_extractor_2 = event_time_extractor.clone();
            let event_time_extractor_3 = event_time_extractor.clone();
            let event_time_extractor_4 = event_time_extractor.clone();
            let event_time_extractor_5 = event_time_extractor.clone();

            events_mgr.on::<VehicleEntersTrafficEvent, _>(move |e| {
                event_time_extractor_1.borrow_mut().on_vet(e);
            });
            events_mgr.on::<VehicleLeavesTrafficEvent, _>(move |e| {
                event_time_extractor_2.borrow_mut().on_vlt(e);
            });
            events_mgr.on::<LinkEnterEvent, _>(move |e| {
                event_time_extractor_3.borrow_mut().on_entered_link(e);
            });
            events_mgr.on::<LinkLeaveEvent, _>(move |e| {
                event_time_extractor_4.borrow_mut().on_left_link(e);
            });

            events_mgr.on_finish(move || {
                event_time_extractor_5.borrow_mut().on_finish();
            });
        })
    }
}

#[cfg(test)]
mod test {
    use crate::trav_time_cum_flow_event_extraction::{
        LinkToPathMap, LinksToMeasureTimeOnSet, TravelTimeAndSumDepPerPathCSVWriter,
    };
    use matsim_rust::simulation::events::EventsManager;
    use matsim_rust::simulation::events::utils::read_events;
    use polars::prelude::*;
    use std::fs::create_dir_all;
    use std::path::PathBuf;

    // FIXME this test will fail since I added new columns
    /// test the travel time per path extractor.
    /// Reads a simplified/shortened events file based on a run on the braess network, and verifies
    /// that the (avg) travel times (per path) extracted match the expected results.
    #[test]
    fn test_tt_per_path_extractor() {
        // this is an "extract" (shortened version) of an events output file from a run on the
        // braess network, with all events not related to vehicles 0, 1, 2, 3, 16, 28 removed,
        // and also for those vehicles, only events relevant for the traveltime extraction left.
        // This makes it possible to verify paths and travel times by hand
        let input_path = PathBuf::from(
            "./../pre_postprocessing/src/tests/resources/simplified_braess_events.xml",
        );

        // the travel time extractor always writes to csv, so we have to test by writing to csv as
        // well
        let tt_output_path = PathBuf::from("./test_output/io/event_time_extraction")
            .join("test_event_extractor_travel_times.csv");
        let sd_output_path = PathBuf::from("./test_output/io/event_time_extraction")
            .join("test_event_extractor_sum_departures.csv");
        let per_veh_data_output_path = PathBuf::from("./test_output/io/event_time_extraction")
            .join("test_event_extractor_per_vehicle_data.csv");
        let num_veh_on_links_output_path = PathBuf::from("./test_output/io/event_time_extraction")
            .join("test_event_extractor_num_vehicles_on_links.csv");
        create_dir_all(tt_output_path.parent().unwrap())
            .expect("Failed to create output directory");

        // register the travel time extractor with the events manager
        let mut event_mgr = EventsManager::new();
        let register_fn = TravelTimeAndSumDepPerPathCSVWriter::register_fn(
            LinkToPathMap::named("braess").unwrap(),
            LinksToMeasureTimeOnSet::named("braess").unwrap(),
            tt_output_path.clone(),
            sd_output_path.clone(),
            per_veh_data_output_path.clone(),
            num_veh_on_links_output_path.clone(),
            1,
        );
        register_fn(&mut event_mgr);

        // read the events from the input file and process them with the events manager, which will
        // publish them to the travel time csv writer
        read_events(&mut event_mgr, &input_path).expect("Failed to read events from input file");
        // finishing will trigger the travel time csv writer to write the results to the output file
        event_mgr.finish();

        // read the tt csv file that was just written into a DataFrame, so that we can compare it to
        // the expected results
        let read_tt_csv = CsvReadOptions::default()
            .try_into_reader_with_file_path(Some(tt_output_path))
            .expect("Failed to read output csv file")
            .finish()
            .unwrap();

        // we expect:
        // this can be verified by hand by considering the departure and arrival times (i.e., enters
        // traffic and leaves traffic times) of vehicles 0, 1, 2, 3, 16 and 28, respectively in the
        // simplified_braess_events.xml file; and the path the vehicles took
        // ┌────────────────┬─────────────────────┬────────────────────┬────────────────────┬─────────────────┐
        // │ departure_time ┆ avg_travel_time_pat ┆ avg_travel_time_pa ┆ avg_travel_time_pa ┆ avg_travel_time │  and some further columsn for avg tt on specific links
        // │ ---            ┆ h_0                 ┆ th_1               ┆ th_2               ┆ ---             │
        // │ f64            ┆ ---                 ┆ ---                ┆ ---                ┆ f64             │
        // │                ┆ f64                 ┆ f64                ┆ f64                ┆                 │
        // ╞════════════════╪═════════════════════╪════════════════════╪════════════════════╪═════════════════╡
        // │ 0.0            ┆ null                ┆ 25.0               ┆ null               ┆ 25.0            │
        // │ 1.0            ┆ null                ┆ 27.0               ┆ null               ┆ 27.0            │
        // │ 2.0            ┆ null                ┆ 29.0               ┆ null               ┆ 29.0            │
        // │ 3.0            ┆ null                ┆ 31.0               ┆ null               ┆ 31.0            │
        // │ 16.0           ┆ null                ┆ null               ┆ 56.0               ┆ 56.0            │
        // │ 28.0           ┆ 67.0                ┆ null               ┆ null               ┆ 67.0            │
        // └────────────────┴─────────────────────┴────────────────────┴────────────────────┴─────────────────┘
        let expected_tt_result = df!(
            "departure_time" => &[0.0, 1.0, 2.0, 3.0, 16.0, 28.0].to_vec(),
            "avg_travel_time_path_0" => &[None, None, None, None, None, Some(67.0)].to_vec(),
            "avg_travel_time_path_1" => &[Some(25.0), Some(27.0), Some(29.0), Some(31.0), None, None].to_vec(),
            "avg_travel_time_path_2" => &[None, None, None, None, Some(56.0), None].to_vec(),
            "avg_travel_time" => &[25.0, 27.0, 29.0, 31.0, 56.0, 67.0].to_vec(),
            "avg_travel_time_on_link_3_5" => &[None, None, None, None, None, Some(40.0)].to_vec(),
            "avg_travel_time_on_link_3_4" => &[Some(5.0), Some(6.0), Some(7.0), Some(8.0), None, None].to_vec(),
            "avg_travel_time_on_link_2_4" => &[None, None, None, None, Some(40.0), None].to_vec(),
            "avg_travel_time_on_link_1_2" => &[Some(5.0), Some(5.0), Some(5.0), Some(5.0), Some(5.0), Some(5.0)].to_vec(),
            "avg_travel_time_on_link_2_3" => &[Some(5.0), Some(6.0), Some(7.0), Some(8.0), None, Some(17.0)].to_vec(),
            "avg_travel_time_on_link_4_5" => &[Some(5.0), Some(5.0), Some(5.0), Some(5.0), Some(6.0), None].to_vec(),
        )
            .expect("Failed to create expected tt result DataFrame");
        assert_eq!(read_tt_csv, expected_tt_result);

        // for the summed departures same thing:
        let read_sd_csv = CsvReadOptions::default()
            .try_into_reader_with_file_path(Some(sd_output_path))
            .expect("Failed to read sd output csv file")
            .finish()
            .unwrap();

        // we expect:
        // (this can also be verified by hand, by considering the departure times of vehicles 0, 1,
        // 2, 3, 16 and 28, and the path they took)
        // ┌────────────────┬────────────────────┬────────────────────┬───────────────────┬───────────────────┐
        // │ departure_time ┆ sum_departures_pat ┆ sum_departures_pat ┆ sum_departures_pa ┆ sum_departures_to │
        // │ ---            ┆ h_0                ┆ h_1                ┆ th_2              ┆ tal               │
        // │ f64            ┆ ---                ┆ ---                ┆ ---               ┆ ---               │
        // │                ┆ f64                ┆ f64                ┆ f64               ┆ f64               │
        // ╞════════════════╪════════════════════╪════════════════════╪═══════════════════╪═══════════════════╡
        // │ 0.0            ┆ 0.0                ┆ 1.0                ┆ 0.0               ┆ 1.0               │
        // │ 1.0            ┆ 0.0                ┆ 2.0                ┆ 0.0               ┆ 2.0               │
        // │ 2.0            ┆ 0.0                ┆ 3.0                ┆ 0.0               ┆ 3.0               │
        // │ 3.0            ┆ 0.0                ┆ 4.0                ┆ 0.0               ┆ 4.0               │
        // │ 16.0           ┆ 0.0                ┆ 4.0                ┆ 1.0               ┆ 5.0               │
        // │ 28.0           ┆ 1.0                ┆ 4.0                ┆ 1.0               ┆ 6.0               │
        // └────────────────┴────────────────────┴────────────────────┴───────────────────┴───────────────────┘
        let expected_sd_result = df!(
            "departure_time" => &[0.0, 1.0, 2.0, 3.0, 16.0, 28.0].to_vec(),
            "sum_departures_path_0" => &[0,0,0,0,0,1].to_vec(),
            "sum_departures_path_1" => &[1,2,3,4,4,4].to_vec(),
            "sum_departures_path_2" => &[0,0,0,0,1,1].to_vec(),
            "sum_departures_total" => &[1,2,3,4,5,6].to_vec(),
        )
        .expect("Failed to create expected sd result DataFrame");

        assert_eq!(read_sd_csv, expected_sd_result);

        let read_per_veh_data_csv = CsvReadOptions::default()
            .try_into_reader_with_file_path(Some(per_veh_data_output_path))
            .expect("Failed to read per vehicle data output csv file")
            .finish()
            .unwrap();

        // we expect:
        // (should in theory be possible to verify by hand, but is a bit more tedious than the other two tables)
        // ┌───────────┬───────────┬───────────┬───────────┬───┬───────────┬───────────┬───────────┬──────────┐
        // │vehicle_id ┆ departure ┆ travel_ti ┆ path_inde ┆ … ┆ travel_ti ┆ travel_ti ┆ travel_ti ┆ travel_t │
        // │           ┆ _time     ┆ me        ┆ x         ┆   ┆ me_on_lin ┆ me_on_lin ┆ me_on_lin ┆ ime_on_l │
        // │ ---       ┆ ---       ┆ ---       ┆ ---       ┆   ┆ k_2_4     ┆ k_1_2     ┆ k_2_3     ┆ ink_4_5  │
        // │ str       ┆ f64       ┆ f64       ┆ u32       ┆   ┆ ---       ┆ ---       ┆ ---       ┆ ---      │
        // │           ┆           ┆           ┆           ┆   ┆ f64       ┆ f64       ┆ f64       ┆ f64      │
        // ╞═══════════╪═══════════╪═══════════╪═══════════╪═══╪═══════════╪═══════════╪═══════════╪══════════╡
        // │ 0         ┆ 0.0       ┆ 25.0      ┆ 1         ┆ … ┆ NaN       ┆ 5.0       ┆ 5.0       ┆ 5.0      │
        // │ 1         ┆ 1.0       ┆ 27.0      ┆ 1         ┆ … ┆ NaN       ┆ 5.0       ┆ 6.0       ┆ 5.0      │
        // │ 2         ┆ 2.0       ┆ 29.0      ┆ 1         ┆ … ┆ NaN       ┆ 5.0       ┆ 7.0       ┆ 5.0      │
        // │ 3         ┆ 3.0       ┆ 31.0      ┆ 1         ┆ … ┆ NaN       ┆ 5.0       ┆ 8.0       ┆ 5.0      │
        // │ 16        ┆ 16.0      ┆ 56.0      ┆ 2         ┆ … ┆ 40.0      ┆ 5.0       ┆ NaN       ┆ 6.0      │
        // │ 28        ┆ 28.0      ┆ 67.0      ┆ 0         ┆ … ┆ NaN       ┆ 5.0       ┆ 17.0      ┆ NaN      │
        // └───────────┴───────────┴───────────┴───────────┴───┴───────────┴───────────┴───────────┴──────────┘
        let expected_per_veh_data_result = df!(
            "vehicle_id" => &[0, 1, 2, 3, 16, 28].to_vec(),
            "departure_time" => &[0.0, 1.0, 2.0, 3.0, 16.0, 28.0].to_vec(),
            "travel_time" => &[25.0, 27.0, 29.0, 31.0, 56.0, 67.0].to_vec(),
            "path_index" => &[1, 1, 1, 1, 2, 0].to_vec(),
            "travel_time_on_link_3_5" => &[f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN, 40.0].to_vec(),
            "travel_time_on_link_3_4" => &[5.0, 6.0, 7.0, 8.0, f64::NAN, f64::NAN].to_vec(),
            "travel_time_on_link_2_4" => &[f64::NAN, f64::NAN, f64::NAN, f64::NAN, 40.0, f64::NAN].to_vec(),
            "travel_time_on_link_1_2" => &[5.0, 5.0, 5.0, 5.0, 5.0, 5.0].to_vec(),
            "travel_time_on_link_2_3" => &[5.0, 6.0, 7.0, 8.0, f64::NAN, 17.0].to_vec(),
            "travel_time_on_link_4_5" => &[5.0, 5.0, 5.0, 5.0, 6.0, f64::NAN].to_vec(),
        )
        .expect("Failed to create expected per vehicle data result DataFrame");

        assert_eq!(read_per_veh_data_csv, expected_per_veh_data_result);

        let read_num_veh_on_links_csv = CsvReadOptions::default()
            .try_into_reader_with_file_path(Some(num_veh_on_links_output_path))
            .expect("Failed to read num vehicles on links output csv file")
            .finish()
            .unwrap();

        let expected_num_veh_on_links_result = df!(
            "time" => &[1.0, 2.0, 3.0, 4.0, 6.0, 7.0, 8.0, 9.0, 11.0, 13.0, 15.0, 16.0, 17.0, 19.0, 21.0, 22.0, 24.0, 25.0, 27.0, 29.0, 30.0, 34.0, 51.0, 62.0, 68.0, 91.0].to_vec(),
            "num_vehicles_on_link_3_5" => &[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1,1,1,0].to_vec(),
            "num_vehicles_on_link_3_4" => &[0,0,0,0,0,0,0,0,1,2,3,2,3,2,2,1,1,0,0,0,0,0,0,0,0,0].to_vec(),
            "num_vehicles_on_link_2_4" => &[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1,1,1,1,1,1,1,1,0,0,0].to_vec(),
            "num_vehicles_on_link_1_2" => &[1,2,3,4,3,2,1,0,0,0,0,0,1,1,1,0,0,0,0,1,1,0,0,0,0,0].to_vec(),
            "num_vehicles_on_link_2_3" => &[0,0,0,0,1,2,3,4,3,2,1,1,0,0,0,0,0,0,0,0,0,1,0,0,0,0].to_vec(),
            "num_vehicles_on_link_4_5" => &[0,0,0,0,0,0,0,0,0,0,0,1,1,2,1,2,1,2,1,1,0,0,0,1,0,0].to_vec(),
        ).expect("Failed to create expected num vehicles on links result DataFrame");

        assert_eq!(read_num_veh_on_links_csv, expected_num_veh_on_links_result);
    }
}
