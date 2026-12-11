using System;
using System.ComponentModel.DataAnnotations;
using System.ComponentModel.DataAnnotations.Schema;

namespace Catalog.Entities
{
    [Table("products")]
    public class Product
    {
        [Key]
        public Guid Id { get; set; }

        [Required, MaxLength(40)]
        public string Sku { get; set; } = "";

        [Required, MaxLength(200)]
        public string Name { get; set; } = "";

        [Column(TypeName = "decimal(18,2)")]
        public decimal Price { get; set; }

        public int StockOnHand { get; set; }

        public bool Discontinued { get; set; }

        public Guid CategoryId { get; set; }

        [ForeignKey(nameof(CategoryId))]
        public Category? Category { get; set; }

        [Timestamp]
        public byte[] RowVersion { get; set; } = Array.Empty<byte>();
    }
}
