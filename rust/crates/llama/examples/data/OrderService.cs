using System;
using System.Threading;
using System.Threading.Tasks;
using Shop.Domain;
using Shop.Messaging;

namespace Shop.Orders
{
    /// <summary>
    /// Places, cancels and ships customer orders. Orders can be cancelled only until they are packed.
    /// </summary>
    public class OrderService : IOrderService
    {
        private readonly IOrderRepository _orders;
        private readonly IInventory _inventory;
        private readonly IEventBus _bus;
        private readonly IClock _clock;

        public OrderService(IOrderRepository orders, IInventory inventory, IEventBus bus, IClock clock)
        {
            _orders = orders;
            _inventory = inventory;
            _bus = bus;
            _clock = clock;
        }

        public async Task<Order> PlaceAsync(NewOrder request, CancellationToken ct)
        {
            if (request.Lines.Count == 0)
                throw new ArgumentException("An order needs at least one line.", nameof(request));

            foreach (var line in request.Lines)
            {
                if (!await _inventory.HasStockAsync(line.Sku, line.Quantity, ct))
                    throw new OutOfStockException(line.Sku);
            }

            var order = Order.Create(request.CustomerId, request.Lines, _clock.UtcNow);
            await _orders.AddAsync(order, ct);
            await _inventory.ReserveAsync(order.Id, request.Lines, ct);
            await _bus.PublishAsync(new OrderPlaced(order.Id, order.CustomerId, order.Total), ct);
            return order;
        }

        public async Task CancelAsync(Guid orderId, string reason, CancellationToken ct)
        {
            var order = await _orders.GetAsync(orderId, ct) ?? throw new NotFoundException(orderId);

            // Once the warehouse has packed the parcel it cannot be recalled.
            if (order.Status >= OrderStatus.Packed)
                throw new InvalidOperationException($"Order {orderId} is already {order.Status}.");

            order.Cancel(reason, _clock.UtcNow);
            await _inventory.ReleaseAsync(orderId, ct);
            await _orders.UpdateAsync(order, ct);
            await _bus.PublishAsync(new OrderCancelled(orderId, reason), ct);
        }

        public async Task MarkShippedAsync(Guid orderId, string trackingNumber, CancellationToken ct)
        {
            var order = await _orders.GetAsync(orderId, ct) ?? throw new NotFoundException(orderId);
            order.Ship(trackingNumber, _clock.UtcNow);
            await _orders.UpdateAsync(order, ct);
            await _bus.PublishAsync(new OrderShipped(orderId, trackingNumber), ct);
        }
    }
}
