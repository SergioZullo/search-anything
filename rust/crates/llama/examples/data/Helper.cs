using System;
using System.Globalization;

namespace App.Common
{
    public static class Helper
    {
        public static decimal Fix(decimal x)
        {
            return Math.Round(x, 2, MidpointRounding.AwayFromZero);
        }

        public static decimal Fix5(decimal x)
        {
            var r = Math.Round(x * 20m, 0, MidpointRounding.AwayFromZero) / 20m;
            return r;
        }

        public static DateTime? P(string s)
        {
            if (DateTime.TryParseExact(s, new[] { "yyyy-MM-dd", "dd.MM.yyyy", "d/M/yyyy" },
                    CultureInfo.InvariantCulture, DateTimeStyles.None, out var d))
                return d;
            return null;
        }

        public static string M(decimal x, string c)
        {
            return c switch
            {
                "CHF" => "CHF " + Fix5(x).ToString("0.00", CultureInfo.InvariantCulture),
                "EUR" => Fix(x).ToString("0.00", CultureInfo.InvariantCulture) + " EUR",
                _ => Fix(x).ToString("0.00", CultureInfo.InvariantCulture) + " " + c
            };
        }
    }
}
