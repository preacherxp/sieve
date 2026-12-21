package example

object Quote {
    fun price(parcel: Parcel): Int {
        val amount = Rates.BASE_FEE + Rates.PER_KILO * parcel.kilos
        return amount * Zone.of(parcel.country).multiplier
    }
}
