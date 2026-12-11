using System;
using System.Collections.Generic;
using static System.Math;
using Money = Acme.Billing.Money;

namespace Acme.Orders;

/// <summary>A parcel on its way.</summary>
/// <param name="Id">The tracking number.</param>
/// <param name="Weight">Kilograms.</param>
public record Parcel(string Id, decimal Weight);

/// <summary>Anything that can be priced.</summary>
public interface IPriced
{
    /// <summary>The price in euros, before tax.</summary>
    decimal Price();
}

// The base of every service in this file.
public abstract class BaseService
{
    protected int Calls;
}

public enum OrderState
{
    /// <summary>Waiting for payment.</summary>
    Pending = 0,
    Paid,
    Cancelled,
}

public delegate void OrderChanged(Order order, OrderState before);

/// <summary>
/// Handles orders: finding, pricing and cancelling them.
/// </summary>
/// <remarks>Safe to call from several threads. See <see cref="Order"/> and <see cref="IPriced.Price"/>.</remarks>
[ApiController]
[Route("orders")]
public partial class OrderService(ILogger<OrderService> log, int limit) : BaseService, IPriced
{
    public const int MaxLines = 200;
    public static readonly TimeSpan Grace = TimeSpan.FromDays(14);
    private readonly List<Order> _orders = new();

    #region Events

    /// <summary>Raised after an order changes state.</summary>
    public event OrderChanged? Changed;

    #endregion

    #region Pricing
    /// <inheritdoc/>
    public decimal Price() => 42m;

    public Order this[int index]
    {
        get => _orders[index];
    }

    public static OrderService operator +(OrderService a, OrderService b) => a;

    public static implicit operator int(OrderService s) => s.Calls;

    /// <summary>Picks the first match.</summary>
    /// <typeparam name="T">The item type.</typeparam>
    /// <param name="items">What to look in.</param>
    /// <param name="pred">The test. Must not be <c>null</c>.</param>
    /// <returns>The match, or <see langword="null"/>.</returns>
    /// <exception cref="ArgumentNullException">When <paramref name="pred"/> is missing.</exception>
    [Obsolete("use Find2")]
    public T? Find<T>(IEnumerable<T> items, Func<T, bool> pred) where T : class
    {
        foreach (var i in items) if (pred(i)) return i;
        return null;
    }
    #endregion

    /// <summary>Cancels an order that has not shipped.</summary>
    /// <param name="id">The order's id.</param>
    /// <returns>True when it was cancelled.</returns>
    [HttpPost("orders/{id}/cancel")]
    [ProducesResponseType(StatusCodes.Status204NoContent)]
    public async Task<bool> CancelAsync(int id, CancellationToken ct = default)
    {
        bool CanCancel(Order o)
        {
            return o.State != OrderState.Paid || o.Age < Grace;
        }

        var order = _orders.Find(o => o.Id == id);
        if (order is null || !CanCancel(order)) return false;
        await Task.Delay(1, ct);
        return true;
    }

    // Debug builds log every call.
#if DEBUG
    public void Trace(string message) => log.LogDebug(message);
#else
    public void Trace(string message) { }
#endif

    decimal IPriced.Price() => Price();

    public OrderService() : this(null!, 0) { }

    ~OrderService() { }

    public string Name { get; init; } = "orders";

    public class Order
    {
        public int Id { get; set; }
        public OrderState State { get; set; }
        public TimeSpan Age { get; set; }
    }
}

public readonly struct Cents(long value) : IEquatable<Cents>
{
    public long Value { get; } = value;

    public bool Equals(Cents other) => Value == other.Value;
}

public class Cache<TKey, TValue> where TKey : notnull where TValue : class, new()
{
    public TValue Get(TKey key) => new();
}
