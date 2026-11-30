package net.cargomarket.omnideliv.courier.data.di

import dagger.Binds
import dagger.Module
import dagger.hilt.InstallIn
import dagger.hilt.components.SingletonComponent
import net.cargomarket.omnideliv.courier.data.location.CourierLocationSource
import net.cargomarket.omnideliv.courier.data.location.FusedCourierLocationSource
import javax.inject.Singleton

@Module
@InstallIn(SingletonComponent::class)
abstract class LocationModule {

    @Binds
    @Singleton
    abstract fun courierLocationSource(impl: FusedCourierLocationSource): CourierLocationSource
}
