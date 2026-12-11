using System;
using System.Collections.Generic;
using System.Linq;

namespace Shop.Pricing
{
    /// <summary>
    /// Works out what a customer pays for a basket: volume discounts, a loyalty discount and a cap.
    /// </summary>
    public class PriceCalculator
    {
        private const decimal MaxTotalDiscount = 0.30m;

        private readonly IPriceList _prices;
        private readonly ILoyaltyTiers _tiers;

        public PriceCalculator(IPriceList prices, ILoyaltyTiers tiers)
        {
            _prices = prices;
            _tiers = tiers;
        }

        public BasketPrice Calculate(Guid customerId, IEnumerable<BasketLine> lines)
        {
            var priced = new List<PricedLine>();
            foreach (var line in lines)
            {
                var unit = _prices.UnitPrice(line.Sku);
                var volume = VolumeDiscount(line.Quantity);
                priced.Add(new PricedLine(line.Sku, line.Quantity, unit, volume));
            }

            var subtotal = priced.Sum(p => p.Quantity * p.UnitPrice);
            var volumeSaving = priced.Sum(p => p.Quantity * p.UnitPrice * p.VolumeDiscount);

            var loyalty = _tiers.DiscountFor(customerId);
            var loyaltySaving = (subtotal - volumeSaving) * loyalty;

            var saving = volumeSaving + loyaltySaving;
            var cap = subtotal * MaxTotalDiscount;
            if (saving > cap)
                saving = cap;

            return new BasketPrice(subtotal, saving, subtotal - saving);
        }

        private static decimal VolumeDiscount(int quantity) => quantity switch
        {
            >= 100 => 0.15m,
            >= 50 => 0.10m,
            >= 10 => 0.05m,
            _ => 0m
        };
    }
}
