// r27-pool: how many spare shells may boot at once follows the machine.
//
// Measured in a 4 vCPU farm VM (sweep r27final1-0505 and the r27-pool A/B):
// the second creation of a run opened a surge that started up to eight pwsh
// spares at normal class at the same moment. That held every core for one to
// three seconds, and the `psmux new-window` client the user had just started
// could not finish: the command took 1.0 s where it takes 40 ms otherwise.
// The surge still grows the pool to its old target, but no more than
// `processors - 1` spares boot at once; the rest are scheduled as earlier ones
// become ready.

use crate::types::{boot_cap_for_cpus, surge_max_for_cpus, WarmPool, WARM_POOL_SURGE_MAX};

fn run_of_two(pool: &mut WarmPool) {
    pool.note_claim(true);
    pool.note_claim(true);
}

#[test]
fn r27_pool_boot_cap_leaves_one_processor_free() {
    assert_eq!(boot_cap_for_cpus(1), 1, "a single processor still refills");
    assert_eq!(boot_cap_for_cpus(2), 1);
    assert_eq!(boot_cap_for_cpus(4), 3);
    assert_eq!(boot_cap_for_cpus(8), 7);
    assert!(boot_cap_for_cpus(16) >= WARM_POOL_SURGE_MAX, "a big machine boots a whole surge at once, as before");
}

#[test]
fn r27_pool_the_surge_target_is_unchanged() {
    for cpus in [1, 2, 4, 8, 32] {
        assert_eq!(surge_max_for_cpus(cpus), WARM_POOL_SURGE_MAX);
    }
    let mut pool = WarmPool::new(3);
    pool.surge_max = surge_max_for_cpus(4);
    pool.boot_cap = boot_cap_for_cpus(4);
    run_of_two(&mut pool);
    assert!(pool.is_surging());
    assert_eq!(pool.effective_target(false), WARM_POOL_SURGE_MAX, "back to back creations still find spares");
}

#[test]
fn r27_pool_booting_counts_in_flight_spawns() {
    let mut pool = WarmPool::new(3);
    assert_eq!(pool.booting(), 0);
    pool.inflight = 2;
    assert_eq!(pool.booting(), 2, "spawns not yet landed are booting");
}

#[test]
fn r27_pool_a_ceiling_at_or_below_the_depth_does_not_surge() {
    // PSMUX_WARM_SURGE_MAX can set a ceiling no deeper than warm-pool-size:
    // there is then nothing to add, so no surge (and no normal class refills).
    let mut pool = WarmPool::new(5);
    pool.surge_max = 2;
    run_of_two(&mut pool);
    assert!(!pool.is_surging());
    assert_eq!(pool.effective_target(false), 5, "warm-pool-size is honoured whatever the ceiling");
}

#[test]
fn r27_pool_a_new_pool_has_no_cap() {
    let mut pool = WarmPool::new(2);
    run_of_two(&mut pool);
    assert!(pool.is_surging());
    assert_eq!(pool.boot_cap, usize::MAX);
    assert_eq!(pool.effective_target(false), WARM_POOL_SURGE_MAX);
}
