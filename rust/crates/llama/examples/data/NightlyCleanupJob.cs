using System;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Ops.Jobs
{
    public class NightlyCleanupJob : BackgroundService
    {
        private readonly IServiceScopeFactory _scopes;
        private readonly ILogger<NightlyCleanupJob> _log;
        private readonly CleanupOptions _options;

        public NightlyCleanupJob(IServiceScopeFactory scopes, ILogger<NightlyCleanupJob> log, IOptions<CleanupOptions> options)
        {
            _scopes = scopes;
            _log = log;
            _options = options.Value;
        }

        protected override async Task ExecuteAsync(CancellationToken stoppingToken)
        {
            while (!stoppingToken.IsCancellationRequested)
            {
                var wait = NextRun(DateTime.Now) - DateTime.Now;
                await Task.Delay(wait, stoppingToken);

                try
                {
                    await RunOnce(stoppingToken);
                }
                catch (Exception e) when (e is not OperationCanceledException)
                {
                    _log.LogError(e, "Nightly cleanup failed; trying again tomorrow");
                }
            }
        }

        private DateTime NextRun(DateTime now)
        {
            var today = now.Date.Add(_options.TimeOfDay);
            return today > now ? today : today.AddDays(1);
        }

        private async Task RunOnce(CancellationToken ct)
        {
            using var scope = _scopes.CreateScope();
            var sessions = scope.ServiceProvider.GetRequiredService<ISessionStore>();
            var removed = await sessions.DeleteExpiredAsync(DateTime.UtcNow - _options.SessionLifetime, ct);

            var cutoff = DateTime.UtcNow - _options.TempFileAge;
            foreach (var file in Directory.EnumerateFiles(_options.TempFolder))
            {
                if (File.GetLastWriteTimeUtc(file) < cutoff)
                    File.Delete(file);
            }

            _log.LogInformation("Cleanup done: {Sessions} expired sessions removed", removed);
        }
    }
}
