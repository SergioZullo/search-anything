using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;

namespace Import
{
    public class DataProcessor
    {
        private readonly IProductStore _store;
        private readonly List<string> _errors = new();

        public DataProcessor(IProductStore store)
        {
            _store = store;
        }

        public IReadOnlyList<string> Errors => _errors;

        public int Process(string path)
        {
            _errors.Clear();
            var lines = File.ReadAllLines(path);
            if (lines.Length == 0)
            {
                _errors.Add("empty file");
                return 0;
            }

            var header = lines[0].Split(';').Select(h => h.Trim().ToLowerInvariant()).ToArray();
            var iSku = Array.IndexOf(header, "sku");
            var iPrice = Array.IndexOf(header, "price");
            var iCur = Array.IndexOf(header, "currency");
            if (iSku < 0 || iPrice < 0)
            {
                _errors.Add("missing sku or price column");
                return 0;
            }

            var batch = new List<PriceRow>();
            var done = 0;
            for (var n = 1; n < lines.Length; n++)
            {
                var parts = lines[n].Split(';');
                if (parts.Length <= Math.Max(iSku, iPrice))
                {
                    _errors.Add($"line {n + 1}: too few columns");
                    continue;
                }

                if (!decimal.TryParse(parts[iPrice], NumberStyles.Number, CultureInfo.InvariantCulture, out var price)
                    || price < 0)
                {
                    _errors.Add($"line {n + 1}: bad price '{parts[iPrice]}'");
                    continue;
                }

                var cur = iCur >= 0 && iCur < parts.Length ? parts[iCur].Trim() : "CHF";
                batch.Add(new PriceRow(parts[iSku].Trim(), price, cur.Length == 0 ? "CHF" : cur));

                if (batch.Count == 500)
                {
                    done += Flush(batch);
                }
            }

            done += Flush(batch);
            return done;
        }

        private int Flush(List<PriceRow> batch)
        {
            if (batch.Count == 0) return 0;
            var n = _store.UpdatePrices(batch);
            var missing = batch.Count - n;
            if (missing > 0) _errors.Add($"{missing} products in a batch were not found");
            batch.Clear();
            return n;
        }
    }

    public record PriceRow(string Sku, decimal Price, string Currency);
}
