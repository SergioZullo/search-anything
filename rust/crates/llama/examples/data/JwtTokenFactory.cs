using System;
using System.IdentityModel.Tokens.Jwt;
using System.Security.Claims;
using System.Text;
using Microsoft.Extensions.Options;
using Microsoft.IdentityModel.Tokens;

namespace Auth
{
    public class JwtTokenFactory : ITokenFactory
    {
        private readonly JwtOptions _options;
        private readonly SigningCredentials _credentials;
        private readonly IClock _clock;

        public JwtTokenFactory(IOptions<JwtOptions> options, IClock clock)
        {
            _options = options.Value;
            _clock = clock;
            var key = new SymmetricSecurityKey(Encoding.UTF8.GetBytes(_options.Secret));
            _credentials = new SigningCredentials(key, SecurityAlgorithms.HmacSha256);
        }

        public string Create(User user, TimeSpan? lifetime = null)
        {
            var now = _clock.UtcNow;
            var claims = new List<Claim>
            {
                new(JwtRegisteredClaimNames.Sub, user.Id.ToString()),
                new(JwtRegisteredClaimNames.Email, user.Email),
                new(JwtRegisteredClaimNames.Jti, Guid.NewGuid().ToString())
            };
            claims.AddRange(user.Roles.Select(r => new Claim(ClaimTypes.Role, r)));

            var token = new JwtSecurityToken(
                issuer: _options.Issuer,
                audience: _options.Audience,
                claims: claims,
                notBefore: now,
                expires: now + (lifetime ?? _options.DefaultLifetime),
                signingCredentials: _credentials);

            return new JwtSecurityTokenHandler().WriteToken(token);
        }
    }
}
