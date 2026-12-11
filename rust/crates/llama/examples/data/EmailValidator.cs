using System;
using System.Linq;
using System.Text.RegularExpressions;

namespace Accounts.Validation
{
    public sealed class EmailValidator : IValidator<string>
    {
        private static readonly Regex Shape =
            new Regex(@"^[^@\s]+@[^@\s]+\.[^@\s]+$", RegexOptions.Compiled | RegexOptions.CultureInvariant);

        private static readonly string[] Disposable = { "mailinator.com", "10minutemail.com", "guerrillamail.com" };

        public ValidationResult Validate(string email)
        {
            if (string.IsNullOrWhiteSpace(email))
                return ValidationResult.Fail("Email is required.");

            if (email.Length > 254)
                return ValidationResult.Fail("Email is too long.");

            if (!Shape.IsMatch(email))
                return ValidationResult.Fail("Email does not look like an address.");

            var domain = email.Substring(email.LastIndexOf('@') + 1);
            if (Disposable.Contains(domain, StringComparer.OrdinalIgnoreCase))
                return ValidationResult.Fail("Disposable addresses are not accepted.");

            return ValidationResult.Ok();
        }
    }
}
