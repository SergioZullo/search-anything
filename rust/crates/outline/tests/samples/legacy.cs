using System;

namespace Acme
{
    namespace Legacy.Reports
    {
        /// <summary>Old report writer.</summary>
        public sealed partial class Writer : IDisposable
        {
            public void Dispose() { }
        }

        public partial class Writer
        {
            /* Writes one line.
               Does not flush. */
            public void Line(string text)
            {
                Console.WriteLine(text);
            }
        }
    }

    internal static class Extensions
    {
        public static string Shout(this string s) => s.ToUpperInvariant();
    }
}
