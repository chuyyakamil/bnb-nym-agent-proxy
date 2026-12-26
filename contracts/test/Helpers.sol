// SPDX-License-Identifier: MIT
pragma solidity 0.8.28;

import {AgentSpendVault} from "../src/AgentSpendVault.sol";

contract RevertingRecipient {
    receive() external payable {
        revert("no thanks");
    }
}

/// Re-enters pay() when paid and records why the inner call failed.
contract ReentrantRecipient {
    AgentSpendVault internal immutable VAULT;
    bytes public innerError;
    uint256 public attempts;

    constructor(AgentSpendVault vault_) {
        VAULT = vault_;
    }

    receive() external payable {
        attempts++;
        try VAULT.pay(payable(address(this)), msg.value, "again") {}
        catch (bytes memory err) {
            innerError = err;
        }
    }
}

/// Worst case: the compromised agent is a contract and is also an allowed recipient.
/// When paid it replays the same memo, then tries a fresh one. Nested payments go to
/// `nestedTo`, or back to itself when that is unset.
contract ReentrantAgent {
    AgentSpendVault public vault;
    bytes public innerError;
    bytes public replayError;
    uint256 public received;
    uint256 public payments;
    uint256 public largest;
    address payable public nestedTo;
    mapping(bytes32 => uint256) public timesPaid;
    uint256 public duplicates;
    uint256 private nonce;
    bytes32 private current;

    function setVault(AgentSpendVault vault_) external {
        vault = vault_;
    }

    function setNestedTo(address payable to) external {
        nestedTo = to;
    }

    function attack(address payable to, uint256 amount, bytes32 memo) external {
        largest = 0;
        current = memo;
        vault.pay(to, amount, memo);
        _count(memo);
    }

    function _count(bytes32 memo) private {
        if (++timesPaid[memo] > 1) duplicates++;
    }

    receive() external payable {
        received += msg.value;
        payments++;
        if (msg.value > largest) largest = msg.value;
        address payable to = nestedTo == address(0) ? payable(address(this)) : nestedTo;
        bytes32 memo = current;
        try vault.pay(to, msg.value, memo) {
            _count(memo);
        } catch (bytes memory err) {
            replayError = err;
        }
        memo = keccak256(abi.encode("nested", ++nonce));
        current = memo;
        try vault.pay(to, msg.value, memo) {
            _count(memo);
        } catch (bytes memory err) {
            innerError = err;
        }
    }
}

/// An owner contract that tries to withdraw again while being paid out.
contract ReentrantOwner {
    AgentSpendVault public vault;
    uint256 public payouts;

    function setVault(AgentSpendVault vault_) external {
        vault = vault_;
    }

    function drain(uint256 amount) external {
        vault.withdraw(payable(address(this)), amount);
    }

    receive() external payable {
        payouts++;
        if (address(vault).balance >= msg.value) vault.withdraw(payable(address(this)), msg.value);
    }
}
