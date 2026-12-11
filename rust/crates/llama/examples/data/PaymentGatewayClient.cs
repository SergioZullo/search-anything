using System;
using System.Net;
using System.Net.Http;
using System.Net.Http.Json;
using System.Threading;
using System.Threading.Tasks;

namespace Billing.Payments
{
    public class PaymentGatewayClient : IPaymentGateway
    {
        private const int MaxAttempts = 3;

        private readonly HttpClient _http;
        private readonly ILogger<PaymentGatewayClient> _log;

        public PaymentGatewayClient(HttpClient http, ILogger<PaymentGatewayClient> log)
        {
            _http = http;
            _log = log;
        }

        public async Task<ChargeResult> ChargeAsync(ChargeRequest request, CancellationToken ct)
        {
            for (var attempt = 1; ; attempt++)
            {
                using var message = new HttpRequestMessage(HttpMethod.Post, "v1/charges")
                {
                    Content = JsonContent.Create(request)
                };
                // The same key on every attempt: the gateway never charges twice for one key.
                message.Headers.Add("Idempotency-Key", request.PaymentId.ToString());

                HttpResponseMessage response;
                try
                {
                    response = await _http.SendAsync(message, ct);
                }
                catch (HttpRequestException e) when (attempt < MaxAttempts)
                {
                    _log.LogWarning(e, "Charge attempt {Attempt} failed to connect", attempt);
                    await Task.Delay(Backoff(attempt), ct);
                    continue;
                }

                if (response.IsSuccessStatusCode)
                    return (await response.Content.ReadFromJsonAsync<ChargeResult>(cancellationToken: ct))!;

                if (response.StatusCode == HttpStatusCode.PaymentRequired)
                    return ChargeResult.Declined(await response.Content.ReadAsStringAsync(ct));

                if ((int)response.StatusCode >= 500 && attempt < MaxAttempts)
                {
                    await Task.Delay(Backoff(attempt), ct);
                    continue;
                }

                throw new PaymentGatewayException(response.StatusCode, await response.Content.ReadAsStringAsync(ct));
            }
        }

        private static TimeSpan Backoff(int attempt) => TimeSpan.FromMilliseconds(200 * Math.Pow(2, attempt - 1));
    }
}
