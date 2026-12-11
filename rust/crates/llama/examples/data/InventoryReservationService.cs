using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Extensions.Logging;

namespace Warehouse.Stock
{
    /// <summary>
    /// Holds stock for orders that have been placed but not shipped. A reservation takes units out of what can be
    /// sold without taking them off the shelf, and it expires if the order is not confirmed in time.
    /// </summary>
    public sealed class InventoryReservationService : IInventory, IDisposable
    {
        private static readonly TimeSpan ReservationLifetime = TimeSpan.FromMinutes(30);

        private readonly IStockLevels _levels;
        private readonly ILogger<InventoryReservationService> _log;
        private readonly IClock _clock;
        private readonly ConcurrentDictionary<string, SemaphoreSlim> _locks = new();
        private readonly ConcurrentDictionary<Guid, Reservation> _reservations = new();
        private readonly Timer _expiry;

        public InventoryReservationService(IStockLevels levels, IClock clock, ILogger<InventoryReservationService> log)
        {
            _levels = levels;
            _clock = clock;
            _log = log;
            _expiry = new Timer(_ => ExpireOld().GetAwaiter().GetResult(), null,
                TimeSpan.FromMinutes(1), TimeSpan.FromMinutes(1));
        }

        public async Task<bool> HasStockAsync(string sku, int quantity, CancellationToken ct)
        {
            var onShelf = await _levels.OnShelfAsync(sku, ct);
            return onShelf - ReservedFor(sku) >= quantity;
        }

        public async Task ReserveAsync(Guid orderId, IReadOnlyList<OrderLine> lines, CancellationToken ct)
        {
            // Lock the SKUs in a fixed order so two orders with the same items cannot wait for each other.
            var skus = lines.Select(l => l.Sku).Distinct().OrderBy(s => s, StringComparer.Ordinal).ToList();
            var taken = new List<SemaphoreSlim>();
            try
            {
                foreach (var sku in skus)
                {
                    var gate = _locks.GetOrAdd(sku, _ => new SemaphoreSlim(1, 1));
                    await gate.WaitAsync(ct);
                    taken.Add(gate);
                }

                foreach (var line in lines)
                {
                    var onShelf = await _levels.OnShelfAsync(line.Sku, ct);
                    if (onShelf - ReservedFor(line.Sku) < line.Quantity)
                        throw new OutOfStockException(line.Sku);
                }

                var reservation = new Reservation(orderId, lines.ToDictionary(l => l.Sku, l => l.Quantity),
                    _clock.UtcNow + ReservationLifetime);
                if (!_reservations.TryAdd(orderId, reservation))
                    throw new InvalidOperationException($"Order {orderId} already has a reservation.");
            }
            finally
            {
                foreach (var gate in taken)
                    gate.Release();
            }
        }

        public Task ReleaseAsync(Guid orderId, CancellationToken ct)
        {
            if (_reservations.TryRemove(orderId, out _))
                _log.LogInformation("Released reservation for order {Order}", orderId);
            return Task.CompletedTask;
        }

        public async Task ConfirmAsync(Guid orderId, CancellationToken ct)
        {
            if (!_reservations.TryRemove(orderId, out var reservation))
                throw new InvalidOperationException($"Order {orderId} has no reservation (it may have expired).");

            foreach (var (sku, quantity) in reservation.Quantities)
            {
                var gate = _locks.GetOrAdd(sku, _ => new SemaphoreSlim(1, 1));
                await gate.WaitAsync(ct);
                try
                {
                    await _levels.RemoveFromShelfAsync(sku, quantity, ct);
                }
                finally
                {
                    gate.Release();
                }
            }
        }

        private int ReservedFor(string sku)
        {
            var total = 0;
            foreach (var reservation in _reservations.Values)
            {
                if (reservation.Quantities.TryGetValue(sku, out var quantity))
                    total += quantity;
            }
            return total;
        }

        private Task ExpireOld()
        {
            var now = _clock.UtcNow;
            foreach (var pair in _reservations)
            {
                if (pair.Value.ExpiresAt > now)
                    continue;

                if (_reservations.TryRemove(pair.Key, out _))
                    _log.LogWarning("Reservation for order {Order} expired and was released", pair.Key);
            }
            return Task.CompletedTask;
        }

        public void Dispose()
        {
            _expiry.Dispose();
            foreach (var gate in _locks.Values)
                gate.Dispose();
        }

        private sealed record Reservation(Guid OrderId, Dictionary<string, int> Quantities, DateTime ExpiresAt);
    }
}
