//! Asynchronous paging for committed, read-only textures.
//! Adapted from iPixzl/larp, a0267cf.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

// Committed read-only textures can be created before paging completes.
// Submitted lists wait on the GPU. A descriptor rewritten in place may
// already be visible to an earlier list, so its writer waits on the CPU.
// Placed resources stay under their heap's existing residency policy.

/// A pending texture and its position on the device's ordered paging timeline.
struct Pending {
    resource: ID3D12Resource,
    value: u64,
}

struct Paging {
    /// One shared fence for every enqueue. D3D12 guarantees EnqueueMakeResident
    /// signals calls in order, so a wait for the newest value covers all
    /// earlier residency requests.
    fence: Option<ID3D12Fence>,
    next_value: u64,
    pending: Vec<Pending>,
    /// Last paging value each command queue has been told to wait for.
    waited: Vec<(usize, u64)>,
}

// VODKA owns one device for the lifetime of the process.
static DEVICE: OnceLock<Option<ID3D12Device3>> = OnceLock::new();
static PAGING: Mutex<Paging> = Mutex::new(Paging {
    fence: None,
    next_value: 0,
    pending: Vec::new(),
    waited: Vec::new(),
});
/// Serialize enqueue calls so their shared fence values and pending records
/// follow the paging queue's guaranteed signal order.
static ENQUEUE: Mutex<()> = Mutex::new(());

/// Entries in [`Paging::pending`]: 0 lets [`gate`] and [`settle`] go by
/// without the lock.
static PENDING: AtomicU64 = AtomicU64::new(0);

/// Textures made resident asynchronously, enqueues refused, CPU waits in
/// [`settle`], queue waits put by [`gate`].
static ASYNC_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn paging() -> std::sync::MutexGuard<'static, Paging> {
    PAGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A resource created with CREATE_NOT_RESIDENT must be enqueued before
/// publication. Older drivers keep the resident creation path.
pub(crate) fn texture_heap_flag(device: &ID3D12Device) -> D3D12_HEAP_FLAGS {
    let paging = DEVICE.get_or_init(|| {
        if !crate::perf_flags::async_resident() {
            return None;
        }
        device
            .cast::<ID3D12Device3>()
            .map_err(|err| {
                tracing::info!(%err, "ID3D12Device3 unavailable, using synchronous texture residency");
            })
            .ok()
    });
    if paging.is_some() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// Hands `resource`, created not resident ([`texture_heap_flag`]), to the
/// paging queue. `false` where that was refused: the caller lets it go and
/// creates it resident, as before.
pub(crate) fn enqueue(device: &ID3D12Device, resource: &ID3D12Resource) -> bool {
    let Ok(pageable) = resource.cast::<ID3D12Pageable>() else {
        return false;
    };
    let Some(Some(paging_device)) = DEVICE.get() else {
        return false;
    };
    // Serialize only residency enqueues. Driver calls stay outside PAGING,
    // the lock used by queue submission and resource retirement.
    let _serial = ENQUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let existing_fence = { paging().fence.clone() };
    let fence = match existing_fence {
        Some(fence) => fence,
        None => {
            // SAFETY: a plain creation on our live device.
            let Ok(fence) = (unsafe { device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else {
                ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
                return false;
            };
            let mut p = paging();
            (*p.fence.get_or_insert_with(|| fence.clone())).clone()
        }
    };
    let value = {
        let mut p = paging();
        let Some(value) = p.next_value.checked_add(1) else {
            ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
            return false;
        };
        p.next_value = value;
        value
    };
    // D3D12 guarantees EnqueueMakeResident calls signal their corresponding
    // fence values in call order. A single increasing timeline therefore
    // lets each queue wait once for the newest outstanding residency batch.
    // SAFETY: a live pageable, device paging queue and our shared fence.
    let asked = unsafe { paging_device.EnqueueMakeResident(D3D12_RESIDENCY_FLAG_NONE, &[Some(pageable)], &fence, value) };
    if let Err(e) = asked {
        ASYNC_COUNTS[1].fetch_add(1, Ordering::Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!(error = %e, "residency: EnqueueMakeResident refused; that texture made resident at its creation (said once)");
        }
        return false;
    }
    let mut p = paging();
    p.pending.push(Pending { resource: resource.clone(), value });
    PENDING.store(p.pending.len() as u64, Ordering::Release);
    ASYNC_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    true
}

/// Retires resources whose value has completed on the shared paging fence.
fn prune(p: &mut Paging, fence: &ID3D12Fence, retired: &mut Vec<ID3D12Resource>) {
    // SAFETY: a plain query (`u64::MAX` once the device is removed).
    let completed = unsafe { fence.GetCompletedValue() };
    let mut i = 0;
    while i < p.pending.len() {
        if completed >= p.pending[i].value {
            retired.push(p.pending.swap_remove(i).resource);
        } else {
            i += 1;
        }
    }
    PENDING.store(p.pending.len() as u64, Ordering::Release);
}

/// Submit a host command list batch behind pending texture paging work.
///
/// # Safety
/// The lists must be closed, valid for this queue, and their resources
/// kept alive until the GPU completes the batch.
pub(crate) unsafe fn execute(queue: &ID3D12CommandQueue, lists: &[Option<ID3D12CommandList>]) {
    gate(queue);
    // SAFETY: the caller meets ExecuteCommandLists' requirements.
    unsafe { queue.ExecuteCommandLists(lists) };
}

fn next_queue_wait(last_waited: u64, pending: impl Iterator<Item = u64>) -> Option<u64> {
    pending.max().filter(|&latest| latest > last_waited)
}

fn gate(queue: &ID3D12CommandQueue) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut retired = Vec::new(); // Release COM references outside the paging lock.
    let key = queue.as_raw() as usize;
    let mut fallback = None;
    let mut p = paging();
    let Some(fence) = p.fence.clone() else { return };
    prune(&mut p, &fence, &mut retired);
    let last = p.waited.iter().find(|(queue_key, _)| *queue_key == key).map_or(0, |(_, value)| *value);
    if let Some(value) = next_queue_wait(last, p.pending.iter().map(|e| e.value)) {
        // One wait for the newest value covers every earlier enqueue on
        // this ordered paging fence, including all textures in this batch.
        // SAFETY: our queue and the shared fence of our device.
        match unsafe { queue.Wait(&fence, value) } {
            Ok(()) => {
                if let Some(index) = p.waited.iter().position(|(queue_key, _)| *queue_key == key) {
                    p.waited[index].1 = value;
                } else {
                    p.waited.push((key, value));
                }
                ASYNC_COUNTS[3].fetch_add(1, Ordering::Relaxed);
            }
            Err(err) => {
                // Never submit a reference to memory that is still being paged in.
                fallback = Some((fence.clone(), value));
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Ordering::Relaxed) {
                    tracing::warn!(error = %err, "residency: a queue could not be told to wait for a texture's residency (said once)");
                }
            }
        }
    }
    drop(p);
    if let Some((fence, value)) = fallback {
        wait_for(&fence, value);
    }
}

#[cfg(test)]
mod tests {
    use super::next_queue_wait;

    #[test]
    fn one_newest_wait_covers_all_earlier_residency_enqueues() {
        assert_eq!(next_queue_wait(0, [1, 2, 3, 4].into_iter()), Some(4));
        assert_eq!(next_queue_wait(2, [1, 3, 4].into_iter()), Some(4));
        assert_eq!(next_queue_wait(4, [1, 2, 3, 4].into_iter()), None);
        assert_eq!(next_queue_wait(0, std::iter::empty()), None);
    }
}

/// Before a view of `resource` is written where a list already sent may
/// read it: waits (on this thread) until the resource is resident, if its
/// residency is still pending.
pub(crate) fn settle(resource: &ID3D12Resource) {
    if PENDING.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut retired = Vec::new();
    let key = resource.as_raw() as usize;
    let wait = {
        let mut p = paging();
        let Some(fence) = p.fence.clone() else { return };
        prune(&mut p, &fence, &mut retired);
        p.pending
            .iter()
            .find(|e| e.resource.as_raw() as usize == key)
            .map(|e| (fence, e.value))
    };
    if let Some((fence, value)) = wait {
        ASYNC_COUNTS[2].fetch_add(1, Ordering::Relaxed);
        let _zone = larp_tracy::zone!("residency: a view waits for its texture");
        wait_for(&fence, value);
    }
}

fn wait_for(fence: &ID3D12Fence, value: u64) {
    // SAFETY: a null event waits synchronously. On failure, poll until
    // completion or device removal (GetCompletedValue returns u64::MAX).
    unsafe {
        if fence
            .SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())
            .is_err()
        {
            while fence.GetCompletedValue() < value {
                std::thread::yield_now();
            }
        }
    }
}

/// For the line of `crate::made`: textures made resident asynchronously,
/// enqueues refused, views that waited, queue waits.
pub(crate) fn async_counts() -> [u64; 4] {
    ASYNC_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}
