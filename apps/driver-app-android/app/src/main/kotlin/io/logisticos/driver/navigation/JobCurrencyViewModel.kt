package io.logisticos.driver.navigation

import androidx.lifecycle.ViewModel
import dagger.hilt.android.lifecycle.HiltViewModel
import io.logisticos.driver.core.network.auth.SessionManager
import javax.inject.Inject

@HiltViewModel
class JobCurrencyViewModel @Inject constructor(session: SessionManager) : ViewModel() {
    val currency: String? = session.getCurrency()
}
