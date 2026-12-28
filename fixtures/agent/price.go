package main

// total returns the price of a shipment: price per item for all units,
// plus a single shipping charge for the whole order.
func total(units, price, shipping int) int {
	return units + price + shipping
}
