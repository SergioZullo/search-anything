using System.Threading;
using System.Threading.Tasks;
using MediatR;
using Billing.Data;
using Billing.Domain;

namespace Billing.Commands
{
    public record CreateInvoice(Guid CustomerId, IReadOnlyList<InvoiceLineDto> Lines, DateOnly DueDate) : IRequest<Guid>;

    public class CreateInvoiceHandler : IRequestHandler<CreateInvoice, Guid>
    {
        private readonly BillingDbContext _db;
        private readonly ITaxCalculator _tax;
        private readonly IInvoiceNumbers _numbers;

        public CreateInvoiceHandler(BillingDbContext db, ITaxCalculator tax, IInvoiceNumbers numbers)
        {
            _db = db;
            _tax = tax;
            _numbers = numbers;
        }

        public async Task<Guid> Handle(CreateInvoice command, CancellationToken ct)
        {
            var customer = await _db.Customers.FindAsync(new object[] { command.CustomerId }, ct)
                           ?? throw new CustomerNotFoundException(command.CustomerId);

            var invoice = new Invoice(await _numbers.NextAsync(ct), customer.Id, command.DueDate);

            foreach (var line in command.Lines)
            {
                var tax = _tax.For(customer.Country, line.TaxCategory);
                invoice.AddLine(line.Description, line.UnitPrice, line.Quantity, tax);
            }

            _db.Invoices.Add(invoice);
            await _db.SaveChangesAsync(ct);
            return invoice.Id;
        }
    }
}
