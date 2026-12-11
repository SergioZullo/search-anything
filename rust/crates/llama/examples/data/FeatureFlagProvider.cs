using System;
using System.Collections.Generic;
using System.Linq;
using Microsoft.Extensions.Configuration;

namespace Platform.Flags
{
    public class FeatureFlagProvider : IFeatureFlags
    {
        private readonly IConfiguration _config;
        private readonly IUserContext _user;

        public FeatureFlagProvider(IConfiguration config, IUserContext user)
        {
            _config = config;
            _user = user;
        }

        public bool IsOn(string flag)
        {
            var section = _config.GetSection("Features:" + flag);
            if (!section.Exists())
                return false;

            if (bool.TryParse(section.Value, out var simple))
                return simple;

            var users = section.GetSection("Users").Get<string[]>() ?? Array.Empty<string>();
            if (users.Contains(_user.Name, StringComparer.OrdinalIgnoreCase))
                return true;

            var percent = section.GetValue<int>("Percent");
            if (percent <= 0)
                return false;

            // The same user always lands in the same bucket, so a feature does not flicker on and off.
            var bucket = Math.Abs(StableHash(flag + ":" + _user.Name)) % 100;
            return bucket < percent;
        }

        private static int StableHash(string text)
        {
            unchecked
            {
                var h = 17;
                foreach (var c in text)
                    h = h * 31 + c;
                return h;
            }
        }
    }
}
